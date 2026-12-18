//! Multi-model: llama-server's router mode. A profile lists models, each with one of its Corral
//! presets (edited in the same editor as a single server), behind one endpoint. Corral writes the
//! router's preset INI from those presets and starts `llama-server --models-preset`, which runs
//! every model as a child server, loaded at startup or on its first request; clients pick a model
//! with the request's "model" field (the entry's id).
//! Pure logic (blocking HTTP: run it in a thread); the screens are in `tui::router`.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::common::*;
use crate::installs::{self, Install};
use crate::preset::{self, Choices, Field, Flag, Flags, ON_OFF, fld};
use crate::server;

/// One model of a profile.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// what clients send as "model" (and the INI section)
    pub id: String,
    /// GGUF path
    pub model: String,
    /// one of the model's named presets ("" = the one selected for it)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preset: String,
    /// loaded when the router starts instead of on the first request
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub startup: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    #[serde(default)]
    pub models: Vec<Entry>,
    /// router options (OPTS keys) that differ from the defaults
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub opts: Preset,
    /// Corral's own rules for its models, by id (see `fleet::policy`)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rules: BTreeMap<String, Rule>,
}

/// What Corral does for a model of a running router that llama.cpp itself doesn't.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    /// loaded again whenever the router unloads it (llama.cpp has no pin)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pin: bool,
    /// unloaded for real (POST /models/unload) after this many minutes without requests:
    /// llama.cpp's sleep doesn't free everything
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_min: Option<u32>,
}

impl Rule {
    pub fn is_empty(&self) -> bool {
        !self.pin && self.ttl_min.is_none()
    }
}

/// Set the rule of model `id` in profile `prof` (an empty one goes).
pub fn set_rule(prof: &mut Profile, id: &str, rule: Rule) {
    if rule.is_empty() {
        prof.rules.remove(id);
    } else {
        prof.rules.insert(id.into(), rule);
    }
}

/// The GPUs model `id` of a profile runs on: its preset's `device` and `ts` ("" = llama.cpp
/// decides). None: no such model.
pub fn model_gpu(state: &State, prof: &Profile, id: &str) -> Option<(String, String)> {
    let e = prof.models.iter().find(|e| e.id == id)?;
    let p = entry_preset(state, e);
    let get = |k: &str| p.get(k).cloned().unwrap_or_default();
    Some((get("device"), get("ts")))
}

/// Put model `id` of a profile on `device` (e.g. "CUDA1", "CUDA0,CUDA1", "" = any) with the
/// split `ts` (e.g. "3,1", "" = llama.cpp's): written into the preset the entry runs with (a named
/// preset is shared with the model's other uses), taken by the router at its next start. Returns
/// the preset's name.
pub fn set_model_gpu(state: &mut State, prof: &Profile, id: &str, device: &str, ts: &str) -> Result<String, String> {
    let e = prof
        .models
        .iter()
        .find(|e| e.id == id)
        .ok_or_else(|| trf!("no model «{id}» in the profile", "nessun modello «{id}» nel profilo"))?;
    let (device, ts) = (device.trim(), ts.trim());
    if !ts.is_empty() {
        preset::check("ts", ts)?;
    }
    if device.contains([';', '#', '\n', ' ']) {
        return Err(trf!("invalid devices «{device}»", "dispositivi «{device}» non validi"));
    }
    let model = Path::new(&e.model);
    let name = if e.preset.is_empty() { preset::preset_name(state, model) } else { e.preset.clone() };
    let mut p = preset::get_named(state, model, &name);
    p.insert("device".into(), device.into());
    p.insert("ts".into(), ts.into());
    preset::put_named(state, model, &name, &p);
    Ok(name)
}

/// llama-server's built-in tools that only read.
pub const READ_TOOLS: &str = "read_file,file_glob_search,grep_search,get_info";

use Choices::{Free, List};
use Flag::{Opt, Toggle};

/// Options of the router process (llama-server hands its command line on to every model too).
pub static OPTS: &[Field] = &[
    fld("host", ["host", "host"], "router", "127.0.0.1", Opt("--host"), Free),
    fld("port", ["port", "porta"], "router", "8080", Opt("--port"), Free),
    fld(
        "api_key",
        ["API keys (general, per client)", "API key (generale, per client)"],
        "router",
        "",
        Opt("--api-key"),
        Free,
    ),
    fld(
        "models_max",
        ["models loaded together (0 = no limit)", "modelli caricati insieme (0 = nessun limite)"],
        "router",
        "4",
        Opt("--models-max"),
        Free,
    ),
    fld(
        "margin",
        ["MiB to keep free per GPU (unloads the least used)", "MiB da tenere liberi per GPU (scarica i meno usati)"],
        "router",
        "",
        Opt("--models-memory-margin"),
        Free,
    ),
    fld(
        "autoload",
        ["load a model at its first request", "carica un modello alla prima richiesta"],
        "router",
        "on",
        Toggle("--models-autoload", "--no-models-autoload"),
        ON_OFF,
    ),
    fld(
        "sleep",
        ["put an idle model to sleep after N seconds", "sospendi un modello inattivo dopo N secondi"],
        "router",
        "",
        Opt("--sleep-idle-seconds"),
        Free,
    ),
    fld(
        "tools",
        ["Web UI built-in tools", "tool integrati della Web UI"],
        "agent",
        "",
        Opt("--tools"),
        List(&["", READ_TOOLS, "all"]),
    ),
    fld(
        "tools_runtime",
        ["where the tools run (e.g. docker:ubuntu:24.04)", "dove girano i tool (es. docker:ubuntu:24.04)"],
        "agent",
        "",
        Opt("--tools-runtime"),
        Free,
    ),
    fld(
        "mcp",
        ["MCP servers (JSON file, Cursor format)", "server MCP (file JSON in formato Cursor)"],
        "agent",
        "",
        Opt("--mcp-servers-config"),
        Free,
    ),
    fld(
        "mcp_proxy",
        ["Web UI MCP proxy", "proxy MCP della Web UI"],
        "agent",
        "off",
        Toggle("--ui-mcp-proxy", ""),
        ON_OFF,
    ),
    fld("extra", ["extra router arguments", "argomenti extra del router"], "extra", "", Flag::No, Free),
];

/// The profile's router options over the defaults.
pub fn opts(p: &Profile) -> Preset {
    let mut o: Preset = OPTS.iter().map(|f| (f.key.to_string(), f.default.to_string())).collect();
    o.extend(p.opts.clone());
    o
}

/// The profile's API keys: the general ones and each client's (see `preset::Keys`).
pub fn keys(p: &Profile) -> preset::Keys {
    preset::Keys::parse(&opts(p)["api_key"])
}

pub fn set_keys(p: &mut Profile, keys: &preset::Keys) {
    let mut o = opts(p);
    o.insert("api_key".into(), keys.value());
    p.opts = opts_diff(&o);
}

/// Only what differs from the defaults (what a profile stores).
pub fn opts_diff(o: &Preset) -> Preset {
    OPTS.iter().filter_map(|f| o.get(f.key).filter(|v| *v != f.default).map(|v| (f.key.into(), v.clone()))).collect()
}

/// A name clients can send and an INI section can hold: letters, digits, `.` `_` `-`.
pub fn id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with(['.', '-'])
        && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// `base` turned into a valid id that isn't in `taken`.
pub fn new_id(base: &str, taken: &[&str]) -> String {
    let s: String =
        base.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).collect();
    let mut s: String = s.trim_matches(['.', '-']).chars().take(48).collect();
    if s.is_empty() {
        s = tr!("model", "modello").into();
    }
    let mut id = s.clone();
    for n in 2.. {
        if !taken.contains(&id.as_str()) {
            break;
        }
        id = format!("{s}-{n}");
    }
    id
}

/// The preset an entry runs with.
pub fn entry_preset(state: &State, e: &Entry) -> Preset {
    let m = Path::new(&e.model);
    if e.preset.is_empty() { preset::get_preset(state, m) } else { preset::get_named(state, m, &e.preset) }
}

/// Keys the router sets itself for each model (it would drop them anyway); the keys are the
/// router's: its models listen on the loopback behind it.
const OWNED: [&str; 5] = ["host", "port", "alias", "api-key", "api-key-file"];

/// The router's preset INI: a section per entry (its id) with the model and its preset's flags as
/// `flag = value` (`= true` for a bare flag). The format has no quoting: ; # and newlines can't
/// appear in a value.
pub fn ini(state: &State, prof: &Profile, flags: Option<&Flags>) -> Result<String, String> {
    if prof.models.is_empty() {
        return Err(tr!(
            "the profile has no models: add at least one",
            "il profilo non ha modelli: aggiungine almeno uno"
        )
        .into());
    }
    let mut seen = HashSet::new();
    let mut out = String::from(tr!(
        "; written by Corral at every start of the profile: changes made here are lost\n",
        "; scritto da Corral a ogni avvio del profilo: le modifiche fatte qui si perdono\n"
    ));
    out += "version = 1\n";
    for e in &prof.models {
        if !id_ok(&e.id) {
            return Err(trf!(
                "invalid id «{}»: letters, digits, . _ - only",
                "id «{}» non valido: solo lettere, cifre, . _ -",
                e.id
            ));
        }
        if !seen.insert(e.id.as_str()) {
            return Err(trf!("the id «{}» is used twice", "l'id «{}» è usato due volte", e.id));
        }
        if !Path::new(&e.model).is_file() {
            return Err(trf!("{}: {} no longer exists", "{}: {} non esiste più", e.id, e.model));
        }
        let p = entry_preset(state, e);
        let mut pairs = preset::pairs(&p, None, flags);
        pairs.extend(preset::extra_pairs(p.get("extra").map_or("", String::as_str)));
        let mut kv = vec![("model".to_string(), e.model.clone())];
        for (flag, v) in pairs {
            let key = flag.trim_start_matches('-').to_string();
            if !OWNED.contains(&key.as_str()) {
                kv.push((key, v.unwrap_or_else(|| "true".into())));
            }
        }
        if e.startup {
            kv.push(("load-on-startup".into(), "true".into()));
        }
        out += &format!("\n[{}]\n", e.id);
        for (k, v) in kv {
            let key_ok = k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && k.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
            if !key_ok || v.contains([';', '#', '\n', '\r']) {
                return Err(trf!(
                    "{}: «{k} {v}» can't be written into the router's preset (no ; # or line breaks)",
                    "{}: «{k} {v}» non si può scrivere nel preset del router (niente ; # a capo)",
                    e.id
                ));
            }
            out += &format!("{k} = {v}\n");
        }
    }
    Ok(out)
}

pub fn ini_path(name: &str) -> PathBuf {
    BASE.join("routers").join(format!("{}.ini", installs::sanitize(name)))
}

/// Write the profile's INI and return the router's command line.
pub fn prepare(state: &State, name: &str, prof: &Profile, inst: &Install) -> Result<Vec<String>, String> {
    let srv = installs::server(inst);
    let flags = preset::supported_flags(&srv);
    if flags.as_ref().is_some_and(|f| !f.contains("--models-preset")) {
        return Err(trf!(
            "{}: this build has no multi-model router, update llama.cpp",
            "{}: questa build non ha il router multi-modello, aggiorna llama.cpp",
            inst.name
        ));
    }
    let text = ini(state, prof, flags.as_deref())?;
    let path = ini_path(name);
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    fs::create_dir_all(path.parent().unwrap_or(&BASE)).map_err(err)?;
    fs::write(&path, text).map_err(err)?;
    Ok(command(&srv, &path, prof, flags.as_deref()))
}

/// `llama-server --models-preset <ini>` with the router options.
pub fn command(srv: &Path, ini: &Path, prof: &Profile, flags: Option<&Flags>) -> Vec<String> {
    let o = opts(prof);
    let mut cmd = vec![ps(srv), "--models-preset".into(), ps(ini)];
    cmd.extend(preset::pairs_in(OPTS, &o, None, flags).into_iter().flat_map(|(f, v)| [Some(f), v]).flatten());
    cmd.extend(shell_split(&o["extra"]));
    cmd
}

/// Environment of the router: an empty llama.cpp cache, so only the profile's models are listed
/// (by default the router also offers every model downloaded with `-hf`).
pub fn env() -> Vec<(String, String)> {
    let dir = BASE.join("cache").join("router-cache");
    let _ = fs::create_dir_all(&dir);
    vec![("LLAMA_CACHE".into(), ps(&dir))]
}

// -- the running router -------------------------------------------------------------------------

/// A model as the router reports it (GET /models, then its events), plus its /metrics when
/// loaded and what Corral learnt of its process.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub id: String,
    /// loaded, loading, unloaded, sleeping, downloading
    pub state: String,
    pub failed: bool,
    pub exit: Option<i64>,
    pub prom: BTreeMap<String, f64>,
    /// when `prom` was read: it is asked less often than /models (see `server::poller`)
    pub prom_at: Option<Instant>,
    /// what the router measured of its memory (only with --models-memory-margin)
    pub memory: Option<Memory>,
    /// the port of its own server (status.args --port; None: never started)
    pub port: Option<u16>,
    /// the GGUF it runs (status.args --model)
    pub file: String,
    /// from the router's "meta": the quantization ("Q4_K - Medium"), the context per sequence,
    /// the training context, the file's size in bytes
    pub quant: String,
    pub n_ctx: Option<u64>,
    pub n_ctx_train: Option<u64>,
    pub size: Option<u64>,
    /// loading or downloading: how far (0..1), from the router's events
    pub progress: Option<f64>,
    /// the last sign of a request (its counters moved, it was loaded on demand)
    pub last_active: Option<Instant>,
    /// when it loaded (None: it was loaded already when Corral first saw it, at `seen_at`)
    pub loaded_at: Option<Instant>,
    pub seen_at: Option<Instant>,
    /// its slots: read only for the model a screen watches (see `Server::watch_model`)
    pub slots: Vec<crate::server::Slot>,
    /// its process, and what it holds: RAM in bytes, VRAM in MiB (None = not known)
    pub pid: Option<u32>,
    pub ram: Option<u64>,
    pub vram: Option<u64>,
}

/// The `memory` of a GET /models entry: what the model needs at the smallest and at the largest
/// context `--fit` may pick, and what it took once loaded. Sizes in bytes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Memory {
    /// unmeasured, measuring, measured, failed
    pub status: String,
    pub min: Option<MemoryUse>,
    pub max: Option<MemoryUse>,
    /// None unless loaded
    pub effective: Option<MemoryUse>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemoryUse {
    pub n_ctx: u64,
    pub devices: Vec<DeviceUse>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceUse {
    /// device (a GPU), host, buffer_type, …
    pub kind: String,
    pub name: String,
    pub model: u64,
    pub context: u64,
    pub compute: u64,
    /// the device's memory and what was free when measured (not reported for the host)
    pub total: Option<u64>,
    pub free: Option<u64>,
}

// for the screens that show where the memory goes
#[allow(dead_code)]
impl DeviceUse {
    /// Bytes it takes in all.
    pub fn bytes(&self) -> u64 {
        self.model + self.context + self.compute
    }
}

#[allow(dead_code)]
impl MemoryUse {
    /// Bytes it takes on all devices.
    pub fn bytes(&self) -> u64 {
        self.devices.iter().map(DeviceUse::bytes).sum()
    }
}

/// One measurement of a model's memory: {"n_ctx", "devices": [{kind, name, model, context,
/// compute, total?, free?}]}; None unless an object.
pub(crate) fn parse_usage(v: &Value) -> Option<MemoryUse> {
    let n = |v: &Value, k: &str| v[k].as_u64();
    v.is_object().then(|| MemoryUse {
        n_ctx: n(v, "n_ctx").unwrap_or(0),
        devices: v["devices"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|d| DeviceUse {
                kind: d["kind"].as_str().unwrap_or_default().into(),
                name: d["name"].as_str().unwrap_or_default().into(),
                model: n(d, "model").unwrap_or(0),
                context: n(d, "context").unwrap_or(0),
                compute: n(d, "compute").unwrap_or(0),
                total: n(d, "total"),
                free: n(d, "free"),
            })
            .collect(),
    })
}

pub(crate) fn parse_memory(v: &Value) -> Option<Memory> {
    v.is_object().then(|| Memory {
        status: v["status"].as_str().unwrap_or_default().into(),
        min: parse_usage(&v["min"]),
        max: parse_usage(&v["max"]),
        effective: parse_usage(&v["effective"]),
    })
}

pub fn parse_models(v: &Value) -> Vec<Status> {
    let list = v["data"].as_array().into_iter().flatten();
    list.map(|m| {
        let s = &m["status"];
        let args: Vec<String> =
            s["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(String::from)).collect();
        let meta = &m["meta"];
        Status {
            id: m["id"].as_str().unwrap_or_default().into(),
            state: s["value"].as_str().unwrap_or("?").into(),
            failed: s["failed"].as_bool().unwrap_or(false),
            exit: s["exit_code"].as_i64(),
            memory: parse_memory(&m["memory"]),
            // "--port 0": not started yet
            port: server::flag_value(&args, "--port").and_then(|p| p.parse().ok()).filter(|&p| p != 0),
            file: server::flag_value(&args, "--model").unwrap_or_default(),
            quant: meta["ftype"].as_str().unwrap_or_default().into(),
            n_ctx: meta["n_ctx"].as_u64(),
            n_ctx_train: meta["n_ctx_train"].as_u64().or_else(|| m["context_length"].as_u64()),
            size: meta["size"].as_u64(),
            ..Status::default()
        }
    })
    .collect()
}

/// Warnings for a profile's models: a preset that uses other computers' GPUs (RPC) runs on this
/// computer alone in a profile, since a router can't give one model its own --rpc.
pub fn launch_notes(state: &State, prof: &Profile) -> Vec<String> {
    let mut notes = vec![];
    for e in &prof.models {
        let hosts = preset::rpc_hosts(&entry_preset(state, e));
        if !hosts.is_empty() {
            notes.push(trf!(
                "{}: its preset uses the GPUs of {} (RPC), not possible in a profile: it runs on this computer only",
                "{}: il suo preset usa le GPU di {} (RPC), non possibile in un profilo: gira solo su questo computer",
                e.id,
                hosts.join(", ")
            ));
        }
    }
    notes
}

pub fn load(base: &str, key: &str, id: &str) -> Result<(), String> {
    server::post_json(base, key, "/models/load", json!({ "model": id }), Duration::from_secs(30)).map(|_| ())
}

pub fn unload(base: &str, key: &str, id: &str) -> Result<(), String> {
    server::post_json(base, key, "/models/unload", json!({ "model": id }), Duration::from_secs(30)).map(|_| ())
}

/// "1 modello", "3 modelli".
pub fn count(n: usize) -> String {
    if n == 1 { tr!("1 model", "1 modello").into() } else { trf!("{n} models", "{n} modelli") }
}

/// Disk size of the profile's models (what loading them all needs, roughly).
pub fn total_size(prof: &Profile) -> u64 {
    prof.models.iter().map(|e| preset::model_size(Path::new(&e.model))).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_with_their_memory() {
        // a real router's answer (llama.cpp b13435, --models-memory-margin set): sizes in bytes
        let v: Value = serde_json::from_str(
            r#"{"data":[{"id":"a","status":{"value":"loaded","args":["llama-server","--port","40001"]},
            "memory":{"status":"measured",
              "min":{"n_ctx":2048,"devices":[{"kind":"host","name":"Host","model":95705856,"context":47185920,"compute":109891584},
                {"kind":"buffer_type","name":"CPU_REPACK","model":7962624,"context":0,"compute":0}]},
              "max":{"n_ctx":8192,"devices":[{"kind":"device","name":"CUDA0","total":25757220864,"free":24387584000,
                "model":4986635264,"context":536870912,"compute":301989888}]},
              "effective":null}},
            {"id":"b","status":{"value":"unloaded","failed":true,"exit_code":1}}]}"#,
        )
        .unwrap();
        let m = parse_models(&v);
        let mem = m[0].memory.as_ref().unwrap();
        assert_eq!(mem.status, "measured");
        let min = mem.min.as_ref().unwrap();
        assert_eq!((min.n_ctx, min.devices.len(), min.devices[0].kind.as_str()), (2048, 2, "host"));
        assert_eq!(min.devices[0].bytes(), 95705856 + 47185920 + 109891584);
        assert_eq!(min.bytes(), min.devices[0].bytes() + 7962624);
        assert_eq!(min.devices[0].total, None, "the host has no total");
        let max = mem.max.as_ref().unwrap();
        assert_eq!((max.devices[0].name.as_str(), max.devices[0].free), ("CUDA0", Some(24387584000)));
        assert_eq!(mem.effective, None, "not loaded yet");
        assert_eq!((m[1].memory.as_ref(), m[1].failed, m[1].exit), (None, true, Some(1)), "no margin: no memory");
    }

    #[test]
    fn models_with_their_port_file_and_quant() {
        // b13435: a loaded model's own port, and "--port 0" for one never started
        let v: Value = serde_json::from_str(
            r#"{"data":[{"id":"a","status":{"value":"loaded","args":["llama-server","--host","127.0.0.1",
              "--port","63317","--alias","a","--model","C:\\m\\Small-Q4_K_M.gguf"]},"context_length":8192,
              "meta":{"n_ctx":2048,"n_ctx_train":8192,"size":103668480,"ftype":"Q4_K - Medium"}},
            {"id":"b","status":{"value":"unloaded","args":["llama-server","--port","0"]},"context_length":4096}]}"#,
        )
        .unwrap();
        let m = parse_models(&v);
        assert_eq!(
            (m[0].port, m[0].file.as_str(), m[0].quant.as_str()),
            (Some(63317), "C:\\m\\Small-Q4_K_M.gguf", "Q4_K - Medium")
        );
        assert_eq!((m[0].n_ctx, m[0].n_ctx_train, m[0].size), (Some(2048), Some(8192), Some(103668480)));
        assert_eq!((m[1].port, m[1].n_ctx_train), (None, Some(4096)));
    }

    #[test]
    fn rules_and_gpus_of_a_profile_model() {
        let mut prof = Profile::default();
        set_rule(&mut prof, "a", Rule { pin: true, ttl_min: None });
        set_rule(&mut prof, "b", Rule { pin: false, ttl_min: Some(15) });
        set_rule(&mut prof, "b", Rule::default());
        assert_eq!(prof.rules.keys().collect::<Vec<_>>(), ["a"], "an empty rule goes");
        // stored only when there are some, read back from an older state without them
        let json = serde_json::to_string(&prof).unwrap();
        assert!(json.contains(r#""rules":{"a":{"pin":true}}"#), "{json}");
        let old: Profile = serde_json::from_str(r#"{"models":[]}"#).unwrap();
        assert!(old.rules.is_empty());

        let mut state = State::default();
        let model = "/m/Two-Q4_K_M.gguf";
        state.presets.entry(model.into()).or_default().insert("big".into(), Preset::new());
        prof.models.push(Entry { id: "two".into(), model: model.into(), preset: "big".into(), startup: false });
        assert_eq!(model_gpu(&state, &prof, "two"), Some((String::new(), String::new())));
        assert_eq!(set_model_gpu(&mut state, &prof, "two", "CUDA0,CUDA1", "3,1").as_deref(), Ok("big"));
        assert_eq!(model_gpu(&state, &prof, "two"), Some(("CUDA0,CUDA1".into(), "3,1".into())));
        assert!(set_model_gpu(&mut state, &prof, "two", "CUDA0", "tre").is_err(), "not a split");
        assert!(set_model_gpu(&mut state, &prof, "nope", "", "").is_err());
        assert_eq!(model_gpu(&state, &prof, "nope"), None);
    }

    #[test]
    fn a_profiles_keys_go_to_its_router_not_to_its_models() {
        let key = "Abcdefghij0123456789Abcdefghij0123456789";
        let mut prof = Profile::default();
        let mut k = keys(&prof);
        k.general.push("main".into());
        k.clients.push(("phone".into(), key.into()));
        set_keys(&mut prof, &k);
        assert_eq!(keys(&prof), k);
        let flags: Flags = ["--models-preset", "--api-key", "--api-key-file"].iter().map(|f| f.to_string()).collect();
        let cmd = command(Path::new("srv"), Path::new("r.ini"), &prof, Some(&flags));
        let file = server::flag_value(&cmd, "--api-key-file").unwrap();
        assert!(fs::read_to_string(file).unwrap().contains(key));
        assert!(!cmd.iter().any(|a| a.contains(key)), "{cmd:?}");
        // a model's own preset keys stay out of the INI: the router holds the keys
        let dir = std::env::temp_dir().join(format!("corral-router-keys-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let model = dir.join("Keyed-Q4_K_M.gguf");
        fs::write(&model, b"GGUF").unwrap();
        let mut state = State::default();
        let p: Preset = [("api_key".to_string(), "own".to_string())].into();
        state.presets.entry(ps(&model)).or_default().insert("k".into(), p);
        prof.models.push(Entry { id: "keyed".into(), model: ps(&model), preset: "k".into(), startup: false });
        let text = ini(&state, &prof, Some(&flags)).unwrap();
        assert!(!text.contains("api-key"), "{text}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_profile_says_rpc_runs_here_only() {
        let mut state = State::default();
        let model = "/m/Lent-Q4_K_M.gguf";
        let lan: Preset = [("rpc".to_string(), "gpu-box".to_string())].into();
        state.presets.entry(model.into()).or_default().insert("lan".into(), lan);
        let entry =
            |preset: &str| Entry { id: "lent".into(), model: model.into(), preset: preset.into(), startup: false };
        let prof = Profile { models: vec![entry("lan")], ..Profile::default() };
        let notes = launch_notes(&state, &prof);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].starts_with("lent:") && notes[0].contains("gpu-box"), "{notes:?}");
        let here = Entry { id: "here".into(), model: "/m/Here-Q4_K_M.gguf".into(), ..Entry::default() };
        assert!(launch_notes(&state, &Profile { models: vec![here], ..Profile::default() }).is_empty());
    }
}
