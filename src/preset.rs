//! Per-model llama-server presets: the parameter table (FIELDS), defaults, validation,
//! the command line, local model discovery and the llama-fit-params memory estimate.
//! Pure logic: no terminal I/O (the editor is `tui::config`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use regex::Regex;

use crate::installs::{self, Install};
use crate::lang::Text;
use crate::{common::*, hub};

pub const KV: &[&str] = &["f16", "bf16", "q8_0", "q5_1", "q5_0", "q4_1", "q4_0", "iq4_nl", "f32"];
pub const ALWAYS: [&str; 4] = ["alias", "mmproj", "host", "port"]; // passed even when equal to the default
/// What llama-fit-params needs to estimate memory (the rest of the preset doesn't change it).
pub const MEMORY_KEYS: &[&str] = &[
    "device",
    "ngl",
    "ctx",
    "fit",
    "fit_target",
    "fit_ctx",
    "fa",
    "ctk",
    "ctv",
    "np",
    "ts",
    "cpu_moe",
    "n_cpu_moe",
    "ot",
    "moe_cache",
    "batch",
    "ubatch",
    "kv_offload",
    "load_mode",
];
pub const INTS: &[&str] = &[
    "port",
    "ctx",
    "np",
    "threads",
    "top_k",
    "seed",
    "reasoning_budget",
    "n_cpu_moe",
    "moe_cache",
    "draft_max",
    "draft_min",
    "batch",
    "ubatch",
    "cache_reuse",
    "models_max",
    "margin",
    "sleep",
    "fit_ctx",
];
pub const FLOATS: &[&str] = &["temp", "top_p", "min_p", "repeat_penalty", "lora_scale"];
pub static RE_SPLIT: LazyLock<Regex> = re!(r"-(\d{5})-of-(\d{5})\.gguf$");

pub enum Flag {
    No,
    Opt(&'static str),
    Toggle(&'static str, &'static str),
}

pub enum Choices {
    Free,
    Mmproj,
    Device,
    Model, // another local GGUF (draft)
    Hosts, // hosts of ~/.ssh/config (RPC)
    Lora,
    Ot, // OT_PRESETS or free text
    List(&'static [&'static str]),
}

pub struct Field {
    pub key: &'static str,
    pub label: Text,
    pub sec: &'static str,     // the section, an identifier: `section_name` is what the user reads
    pub default: &'static str, // '' = server default, flag omitted
    pub flag: Flag,
    pub choices: Choices,
}

pub(crate) const fn fld(
    key: &'static str,
    label: Text,
    sec: &'static str,
    default: &'static str,
    flag: Flag,
    choices: Choices,
) -> Field {
    Field { key, label, sec, default, flag, choices }
}

use Choices::{Free, List};
use Flag::{Opt, Toggle};

/// Shortcuts for -ot (tensor name regex = buffer type); llama.cpp's own MoE pattern, see common/fit.cpp.
pub const OT_PRESETS: &[(&str, Text)] = &[
    (
        r"\.ffn_(up|down|gate_up|gate)_(ch|)exps=CPU",
        ["all MoE experts in RAM (like --cpu-moe)", "tutti gli esperti MoE in RAM (come --cpu-moe)"],
    ),
    (
        r"\.ffn_(up|gate_up|gate)_(ch|)exps=CPU",
        ["up/gate experts in RAM, down on GPU", "esperti up/gate in RAM, down su GPU"],
    ),
    (
        r"blk\.\d*[13579]\.ffn_(up|down|gate_up|gate)_(ch|)exps=CPU",
        ["experts of the odd layers in RAM (half)", "esperti dei layer dispari in RAM (metà)"],
    ),
];

/// A section's name as the user reads it (`Field::sec` is the identifier the code compares).
pub fn section_name(sec: &'static str) -> &'static str {
    match sec {
        "memoria" => tr!("memory", "memoria"),
        "avanzate" => tr!("advanced", "avanzate"),
        other => other, // base, moe, draft, server, sampling, template, extra, router, agent
    }
}

pub(crate) const ON_OFF: Choices = List(&["on", "off"]);
const SRV_ON_OFF: Choices = List(&["", "on", "off"]);

// Opt("a|b"): the first spelling this build knows wins (renamed flags); sections "moe" (dense models)
// and "avanzate" start collapsed in the editor.
pub static FIELDS: &[Field] = &[
    fld("alias", ["alias", "alias"], "base", "", Opt("--alias"), Free),
    fld("mmproj", ["mmproj (vision)", "mmproj (vision)"], "base", "", Opt("--mmproj"), Choices::Mmproj),
    fld("host", ["host", "host"], "base", "127.0.0.1", Opt("--host"), Free),
    fld("port", ["port", "porta"], "base", "8080", Opt("--port"), Free),
    fld(
        "api_key",
        ["API keys (general, per client)", "API key (generale, per client)"],
        "base",
        "",
        Opt("--api-key"),
        Free,
    ),
    fld("device", ["devices", "dispositivi"], "memoria", "", Opt("-dev"), Choices::Device),
    fld("ngl", ["layers on GPU", "layer su GPU"], "memoria", "auto", Opt("-ngl"), Free),
    fld("ctx", ["context (0 = the model's)", "contesto (0 = dal modello)"], "memoria", "0", Opt("-c"), Free),
    fld("fit", ["auto-fit to memory", "auto-fit in memoria"], "memoria", "on", Opt("-fit"), ON_OFF),
    fld(
        "fit_target",
        ["VRAM to leave free (MiB)", "VRAM da lasciare libera (MiB)"],
        "memoria",
        "",
        Opt("-fitt|--fit-target"),
        Free,
    ),
    fld(
        "fit_ctx",
        ["auto-fit's minimum context", "contesto minimo dell'auto-fit"],
        "memoria",
        "",
        Opt("-fitc|--fit-ctx"),
        Free,
    ),
    fld("fa", ["flash attention", "flash attention"], "memoria", "auto", Opt("-fa"), List(&["auto", "on", "off"])),
    fld("ctk", ["KV cache K", "KV cache K"], "memoria", "f16", Opt("-ctk"), List(KV)),
    fld("ctv", ["KV cache V", "KV cache V"], "memoria", "f16", Opt("-ctv"), List(KV)),
    fld("ts", ["split across GPUs (e.g. 3,1)", "ripartizione tra GPU (es. 3,1)"], "memoria", "", Opt("-ts"), Free),
    // hosts that lend their GPUs (llama.cpp RPC): --rpc with their tunnels, added at launch (see
    // `server::add_rpc`)
    fld("rpc", ["other hosts' GPUs (RPC)", "GPU di altri host (RPC)"], "memoria", "", Flag::No, Choices::Hosts),
    fld("cpu_moe", ["all experts in RAM", "tutti gli esperti in RAM"], "moe", "off", Toggle("--cpu-moe", ""), ON_OFF),
    fld(
        "n_cpu_moe",
        ["experts in RAM: first N layers", "esperti in RAM: primi N layer"],
        "moe",
        "",
        Opt("--n-cpu-moe"),
        Free,
    ),
    fld("ot", ["tensor overrides (-ot)", "override tensori (-ot)"], "moe", "", Opt("-ot"), Choices::Ot),
    fld("moe_cache", ["experts' GPU cache (MiB)", "cache GPU esperti (MiB)"], "moe", "", Opt("--moe-cache-mib"), Free),
    fld("draft", ["draft model", "modello draft"], "draft", "", Opt("-md"), Choices::Model),
    fld(
        "spec_type",
        ["speculative type", "tipo speculative"],
        "draft",
        "",
        Opt("--spec-type"),
        List(&["", "draft-simple", "draft-mtp", "ngram-mod", "ngram-simple", "ngram-map-k", "none"]),
    ),
    fld("ngld", ["draft layers on GPU", "layer draft su GPU"], "draft", "", Opt("-ngld"), Free),
    fld("draft_max", ["draft tokens max", "token draft max"], "draft", "", Opt("--spec-draft-n-max|--draft-max"), Free),
    fld("draft_min", ["draft tokens min", "token draft min"], "draft", "", Opt("--spec-draft-n-min|--draft-min"), Free),
    fld("np", ["parallel slots (-1 auto)", "slot paralleli (-1 auto)"], "server", "-1", Opt("-np"), Free),
    fld("threads", ["CPU threads (-1 auto)", "thread CPU (-1 auto)"], "server", "-1", Opt("-t"), Free),
    // chat / --embeddings / --rerank (see `pairs`)
    fld("usage", ["model use", "uso del modello"], "server", "chat", Flag::No, List(&["chat", "embedding", "rerank"])),
    fld("temp", ["temperature", "temperature"], "sampling", "", Opt("--temp"), Free),
    fld("top_p", ["top-p", "top-p"], "sampling", "", Opt("--top-p"), Free),
    fld("top_k", ["top-k", "top-k"], "sampling", "", Opt("--top-k"), Free),
    fld("min_p", ["min-p", "min-p"], "sampling", "", Opt("--min-p"), Free),
    fld("repeat_penalty", ["repeat penalty", "repeat penalty"], "sampling", "", Opt("--repeat-penalty"), Free),
    fld("seed", ["seed", "seed"], "sampling", "", Opt("-s"), Free),
    fld("jinja", ["jinja template", "template jinja"], "template", "on", Toggle("--jinja", "--no-jinja"), ON_OFF),
    fld(
        "chat_template_file",
        ["custom template file", "file template custom"],
        "template",
        "",
        Opt("--chat-template-file"),
        Free,
    ),
    fld("reasoning", ["reasoning", "reasoning"], "template", "auto", Opt("-rea"), List(&["auto", "on", "off"])),
    fld(
        "reasoning_format",
        ["reasoning format", "formato reasoning"],
        "template",
        "",
        Opt("--reasoning-format"),
        List(&["", "none", "deepseek", "deepseek-legacy"]),
    ),
    fld(
        "reasoning_budget",
        ["reasoning budget (-1 ∞)", "budget reasoning (-1 ∞)"],
        "template",
        "-1",
        Opt("--reasoning-budget"),
        Free,
    ),
    fld(
        "reasoning_effort",
        ["reasoning effort", "reasoning effort"],
        "template",
        "default",
        Opt("--reasoning-effort"),
        List(&["default", "minimal", "low", "medium", "high", "xhigh", "max"]),
    ),
    fld("lora", ["LoRA adapter", "adattatore LoRA"], "avanzate", "", Opt("--lora"), Choices::Lora),
    fld("lora_scale", ["LoRA scale", "scala LoRA"], "avanzate", "", Opt("--lora-scaled"), Free),
    fld(
        "pooling",
        ["embedding pooling", "pooling embedding"],
        "avanzate",
        "",
        Opt("--pooling"),
        List(&["", "none", "mean", "cls", "last", "rank"]),
    ),
    fld("batch", ["logical batch (-b)", "batch logico (-b)"], "avanzate", "", Opt("-b"), Free),
    fld("ubatch", ["physical batch (-ub)", "batch fisico (-ub)"], "avanzate", "", Opt("-ub"), Free),
    fld(
        "load_mode",
        ["model loading", "caricamento modello"],
        "avanzate",
        "auto",
        Opt("-lm"),
        List(&["auto", "none", "mmap", "mlock", "mmap+mlock", "dio"]),
    ),
    fld(
        "kv_offload",
        ["KV cache on GPU", "KV cache su GPU"],
        "avanzate",
        "on",
        Toggle("--kv-offload", "--no-kv-offload"),
        ON_OFF,
    ),
    fld(
        "cache_reuse",
        ["cache reuse (tokens, 0 = no)", "cache reuse (token, 0 = no)"],
        "avanzate",
        "",
        Opt("--cache-reuse"),
        Free,
    ),
    fld(
        "cont_batching",
        ["continuous batching", "continuous batching"],
        "avanzate",
        "on",
        Toggle("--cont-batching", "--no-cont-batching"),
        ON_OFF,
    ),
    fld("metrics", ["endpoint /metrics", "endpoint /metrics"], "avanzate", "off", Toggle("--metrics", ""), ON_OFF),
    fld("slots", ["endpoint /slots", "endpoint /slots"], "avanzate", "", Toggle("--slots", "--no-slots"), SRV_ON_OFF),
    fld("props", ["POST /props", "POST /props"], "avanzate", "off", Toggle("--props", ""), ON_OFF),
    fld("extra", ["extra arguments", "argomenti extra"], "extra", "", Flag::No, Free),
];

// -- local models ------------------------------------------------------------------

pub(crate) fn model_dirs() -> Vec<PathBuf> {
    [Some(hub::models_dir()), BASE.parent().map(|p| p.join("models"))].into_iter().flatten().collect()
}

pub(crate) fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "gguf") && p.is_file() {
            out.push(p);
        }
    }
}

/// Bytes of a model, all the parts of a split one.
pub fn model_size(p: &Path) -> u64 {
    crate::models::parts(p).iter().map(|f| fs::metadata(f).map_or(0, |m| m.len())).sum()
}

pub fn mmprojs_near(p: &Path) -> Vec<PathBuf> {
    let dir = fs::read_dir(p.parent().unwrap_or(Path::new("."))).into_iter().flatten().flatten();
    let mut v: Vec<PathBuf> = dir
        .map(|e| e.path())
        .filter(|f| {
            let n = fname(&ps(f)).to_lowercase();
            n.ends_with(".gguf") && n.contains("mmproj")
        })
        .collect();
    v.sort();
    v
}

// -- presets ---------------------------------------------------------------------------

pub fn base_alias(p: &Path) -> String {
    let name = ps(p);
    let name = fname(&name);
    let mut stem = RE_SPLIT.replace(name, "").into_owned();
    if let Some(s) = stem.strip_suffix(".gguf") {
        stem = s.to_string();
    }
    if let Some(q) = hub::quant_of(name)
        && let Some(i) = stem.to_ascii_uppercase().rfind(&q)
        && i > 0
    {
        stem.truncate(i);
    }
    match stem.trim_end_matches(['-', '.', '_']) {
        "" => p.file_stem().map_or(String::new(), |s| s.to_string_lossy().into_owned()),
        s => s.to_string(),
    }
}

pub fn defaults(model: &Path) -> Preset {
    let mut d: Preset = FIELDS.iter().map(|f| (f.key.to_string(), f.default.to_string())).collect();
    d.insert("alias".into(), base_alias(model));
    let near: Vec<String> = mmprojs_near(model).iter().map(|p| ps(p)).collect();
    d.insert("mmproj".into(), hub::best_mmproj(&near).map(|i| near[i].clone()).unwrap_or_default());
    d
}

/// The selected preset of `model` over the defaults.
pub fn get_preset(state: &State, model: &Path) -> Preset {
    get_named(state, model, &preset_name(state, model))
}

/// Preset `name` of `model` over the defaults (an unknown name = just the defaults).
pub fn get_named(state: &State, model: &Path, name: &str) -> Preset {
    let mut p = defaults(model);
    if let Some(saved) = state.presets.get(&ps(model)).and_then(|n| n.get(name)) {
        p.extend(saved.clone());
    }
    p
}

/// Store only what differs from the defaults into the selected preset, then write state.json.
pub fn put_preset(state: &mut State, model: &Path, preset: &Preset) -> Result<(), String> {
    let name = preset_name(state, model);
    state.presets.entry(ps(model)).or_default().insert(name, diff(model, preset));
    save_state(state)
}

/// Store `values` as preset `name` of `model` (only what differs from the defaults), replacing
/// one with that name; which preset is selected doesn't change. The caller writes state.json.
pub fn put_named(state: &mut State, model: &Path, name: &str, values: &Preset) {
    state.presets.entry(ps(model)).or_default().insert(name.into(), diff(model, values));
}

/// `preset` minus the values equal to the model's defaults.
pub fn diff(model: &Path, preset: &Preset) -> Preset {
    let d = defaults(model);
    preset.iter().filter(|(k, v)| d.get(*k) != Some(v)).map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// Saved preset names of `model` ("default" when it has none yet).
pub fn preset_names(state: &State, model: &Path) -> Vec<String> {
    match state.presets.get(&ps(model)) {
        Some(n) if !n.is_empty() => n.keys().cloned().collect(),
        _ => vec![DEFAULT_PRESET.into()],
    }
}

/// Name of the preset in use for `model`.
pub fn preset_name(state: &State, model: &Path) -> String {
    let names = preset_names(state, model);
    state.preset_sel.get(&ps(model)).filter(|s| names.contains(s)).cloned().unwrap_or_else(|| names[0].clone())
}

pub fn select_preset(state: &mut State, model: &Path, name: &str) {
    state.preset_sel.insert(ps(model), name.into());
}

/// New preset `name` with `values` (only what differs from the defaults), made the selected one.
pub fn add_preset(state: &mut State, model: &Path, name: &str, values: Preset) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(tr!("the name can't be empty", "il nome non può essere vuoto").into());
    }
    let named = state.presets.entry(ps(model)).or_default();
    if named.contains_key(name) {
        return Err(trf!("a preset \"{name}\" already exists", "esiste già un preset \"{name}\""));
    }
    named.insert(name.into(), values);
    select_preset(state, model, name);
    Ok(())
}

/// Rename preset `from` of `model`; the multi-model profiles that run it follow the new name.
pub fn rename_preset(state: &mut State, model: &Path, from: &str, to: &str) -> Result<(), String> {
    let values = state.presets.get(&ps(model)).and_then(|n| n.get(from)).cloned().unwrap_or_default();
    let sel = preset_name(state, model);
    add_preset(state, model, to, values)?;
    state.presets.entry(ps(model)).or_default().remove(from);
    select_preset(state, model, if sel == from { to.trim() } else { &sel });
    let key = ps(model);
    for entry in state.routers.values_mut().flat_map(|p| &mut p.models) {
        if entry.model == key && entry.preset == from {
            entry.preset = to.trim().to_string();
        }
    }
    Ok(())
}

/// Names of the multi-model profiles that run `model` with preset `name`.
pub fn profiles_using(state: &State, model: &Path, name: &str) -> Vec<String> {
    let key = ps(model);
    let uses = |p: &crate::router::Profile| p.models.iter().any(|e| e.model == key && e.preset == name);
    state.routers.iter().filter(|(_, p)| uses(p)).map(|(n, _)| n.clone()).collect()
}

/// Remove preset `name`; the last one can't go (it just goes back to the defaults), nor one that a
/// multi-model profile runs (it would silently start with the defaults).
pub fn delete_preset(state: &mut State, model: &Path, name: &str) -> Result<(), String> {
    let users = profiles_using(state, model, name);
    if !users.is_empty() {
        return Err(trf!(
            "the multi-model profile {} uses it: change the preset there, then delete it",
            "lo usa il profilo multi-modello {}: cambia lì il preset, poi eliminalo",
            users.join(", ")
        ));
    }
    let Some(named) = state.presets.get_mut(&ps(model)).filter(|n| n.len() > 1) else {
        return Err(tr!(
            "it's the only preset: use \"reset to defaults\" in the editor",
            "è l'unico preset: usa \"ripristina default\" nell'editor"
        )
        .into());
    };
    named.remove(name);
    if state.preset_sel.get(&ps(model)).is_some_and(|s| s == name) {
        state.preset_sel.remove(&ps(model));
    }
    Ok(())
}

/// A server is starting with `model`: remember it as the last one and when it was used.
pub fn mark_used(state: &mut State, model: &Path) {
    state.last_model = Some(ps(model));
    state.last_used.insert(ps(model), stamp());
}

/// The command line for `binary` (flags this build doesn't know are left out, see `args`).
pub fn build_cmd(binary: &Path, model: &Path, p: &Preset, only: Option<&[&str]>) -> Vec<String> {
    let mut cmd = vec![ps(binary), "-m".into(), ps(model)];
    cmd.extend(args(p, only, cached_flags(binary).as_deref()));
    if only.is_none() {
        cmd.extend(shell_split(p.get("extra").map_or("", String::as_str)));
    }
    cmd
}

/// Preset -> flags. Only values that differ from the server defaults become flags; with `flags`
/// (the build's `--help`) unknown ones are dropped and renamed ones respelled, so a preset
/// never breaks another build. `only` restricts to a subset of keys. No "extra" here.
pub fn args(p: &Preset, only: Option<&[&str]>, flags: Option<&Flags>) -> Vec<String> {
    pairs(p, only, flags).into_iter().flat_map(|(f, v)| std::iter::once(f).chain(v)).collect()
}

/// A flag and its value, if it takes one.
pub type Pair = (String, Option<String>);

/// `args` as (flag, value) pairs: the router's preset INI writes them as `flag = value`.
pub fn pairs(p: &Preset, only: Option<&[&str]>, flags: Option<&Flags>) -> Vec<Pair> {
    pairs_in(FIELDS, p, only, flags)
}

/// `pairs` over another parameter table (the router's options).
pub fn pairs_in(fields: &[Field], p: &Preset, only: Option<&[&str]>, flags: Option<&Flags>) -> Vec<Pair> {
    let has = |f: &str| flags.is_none_or(|s| s.contains(f));
    let get = |k: &str| p.get(k).map_or("", String::as_str);
    let flag = |f: &str| (f.to_string(), None);
    let mut out: Vec<Pair> = vec![];
    for f in fields {
        let v = get(f.key);
        let unset = v.is_empty();
        let left_out = only.is_some_and(|o| !o.contains(&f.key));
        // a toggle whose build lacks the other side may have another default there (a build with
        // --jinja but no --no-jinja starts with jinja off): the wanted side is said out loud
        let one_sided = match f.flag {
            Toggle(on, off) if !on.is_empty() && !off.is_empty() => flags.is_some_and(|s| {
                let (want, other) = if v == "on" { (on, off) } else { (off, on) };
                s.contains(want) && !s.contains(other)
            }),
            _ => false,
        };
        let server_default = v == f.default && !ALWAYS.contains(&f.key) && !one_sided;
        if unset || left_out || server_default {
            continue;
        }
        let words: Vec<Pair> = match (f.key, &f.flag) {
            ("lora_scale", _) => continue, // goes with "lora"
            ("lora", _) if !matches!(get("lora_scale"), "" | "1") => {
                // ponytail: FNAME:SCALE syntax of current builds; very old ones took two arguments
                if !has("--lora-scaled") {
                    continue;
                }
                vec![("--lora-scaled".into(), Some(format!("{v}:{}", get("lora_scale"))))]
            }
            ("api_key", _) => key_pairs(&Keys::parse(v), flags),
            ("usage", _) => match v {
                "embedding" if has("--embeddings") => vec![flag("--embeddings")],
                "rerank" if has("--rerank") => vec![flag("--rerank")],
                _ => continue,
            },
            (_, Opt(spec)) => match spec.split('|').find(|s| has(s)) {
                Some(s) => vec![(s.into(), Some(v.into()))],
                None if f.key == "load_mode" => match legacy_load(v) {
                    Some(w) if w.iter().all(|x| has(x)) => w.iter().map(|x| flag(x)).collect(),
                    _ => continue,
                },
                None => continue,
            },
            (_, Toggle(on, off)) => {
                let word = if v == "on" { on } else { off };
                if word.is_empty() || !has(word) {
                    continue; // no flag for this side (or not in this build)
                }
                vec![flag(word)]
            }
            (_, Flag::No) => continue,
        };
        out.extend(words);
    }
    // newer builds only speculate with a plain draft model when asked to
    let draft = !get("draft").is_empty() && only.is_none_or(|o| o.contains(&"draft"));
    if draft && get("spec_type").is_empty() && flags.is_some_and(|s| s.contains("--spec-type")) {
        out.push(("--spec-type".into(), Some("draft-simple".into())));
    }
    out
}

// -- API keys ------------------------------------------------------------------------------------

/// The API keys of a preset or of a profile's router, as their "api_key" value holds them: a
/// comma-separated list (what llama-server's --api-key takes) where a general key is plain and a
/// client's own key is `name=key`. A client's key is generated (`new_key`: 32+ letters and
/// digits), so a plain key with "=" in it, as a base64 one, stays a plain key.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keys {
    /// for Corral's own calls and for every client without a key of its own
    pub general: Vec<String>,
    /// (client name, key)
    pub clients: Vec<(String, String)>,
}

/// Generated keys: long enough to be unguessable, letters and digits so any client takes them.
const KEY_LEN: usize = 40;

impl Keys {
    pub fn parse(v: &str) -> Self {
        let mut k = Self::default();
        for item in v.split(',').map(str::trim).filter(|i| !i.is_empty()) {
            match item.split_once('=') {
                Some((name, key)) if client_name_ok(name) && generated(key) => {
                    k.clients.push((name.into(), key.into()));
                }
                _ => k.general.push(item.into()),
            }
        }
        k
    }

    /// Back to an "api_key" value.
    pub fn value(&self) -> String {
        let clients = self.clients.iter().map(|(n, k)| format!("{n}={k}"));
        self.general.iter().cloned().chain(clients).collect::<Vec<_>>().join(",")
    }

    pub fn is_empty(&self) -> bool {
        self.general.is_empty() && self.clients.is_empty()
    }

    /// Every key llama-server takes: the general ones first (the first one is Corral's own).
    pub fn all(&self) -> Vec<&str> {
        self.general.iter().map(String::as_str).chain(self.clients.iter().map(|(_, k)| k.as_str())).collect()
    }

    /// The key of client `name`, if it has one (names compare without case and punctuation:
    /// "Open WebUI" is "open-webui").
    pub fn of_client(&self, name: &str) -> Option<&str> {
        self.clients.iter().find(|(n, _)| same_client(n, name)).map(|(_, k)| k.as_str())
    }

    /// A new client with a generated key; returns the key.
    pub fn add(&mut self, name: &str) -> Result<String, String> {
        let name = name.trim();
        self.check_name(name, None)?;
        let key = new_key()?;
        self.clients.push((name.into(), key.clone()));
        Ok(key)
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        let to = to.trim();
        self.check_name(to, Some(from))?;
        if let Some(c) = self.clients.iter_mut().find(|(n, _)| n == from) {
            c.0 = to.into();
        }
        Ok(())
    }

    /// The client's key no longer opens the server (from its next start).
    pub fn revoke(&mut self, name: &str) {
        self.clients.retain(|(n, _)| n != name);
    }

    fn check_name(&self, name: &str, except: Option<&str>) -> Result<(), String> {
        if !client_name_ok(name) {
            return Err(trf!(
                "invalid name «{name}»: letters, digits, spaces, . _ - (up to 32)",
                "nome «{name}» non valido: lettere, cifre, spazi, . _ - (fino a 32)"
            ));
        }
        if self.clients.iter().any(|(n, _)| Some(n.as_str()) != except && same_client(n, name)) {
            return Err(trf!("the client «{name}» already has a key", "il client «{name}» ha già una chiave"));
        }
        Ok(())
    }
}

/// The API keys of preset `name` of `model`.
pub fn keys_of(state: &State, model: &Path, name: &str) -> Keys {
    Keys::parse(&get_named(state, model, name)["api_key"])
}

/// Store `keys` in preset `name` of `model` (the caller writes state.json).
pub fn set_keys(state: &mut State, model: &Path, name: &str, keys: &Keys) {
    let mut p = get_named(state, model, name);
    p.insert("api_key".into(), keys.value());
    put_named(state, model, name, &p);
}

/// A client's name: it goes in a comment of the key file and before "=" in the list.
pub fn client_name_ok(name: &str) -> bool {
    name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !name.ends_with(' ')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || " ._-".contains(c))
}

fn generated(key: &str) -> bool {
    key.len() >= 32 && key.chars().all(|c| c.is_ascii_alphanumeric())
}

fn same_client(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    norm(a) == norm(b)
}

/// A new key: KEY_LEN letters and digits from the system's random generator.
pub fn new_key() -> Result<String, String> {
    const ABC: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(KEY_LEN);
    while out.len() < KEY_LEN {
        let mut buf = [0u8; 64];
        os_random(&mut buf).map_err(|e| trf!("no random numbers: {e}", "numeri casuali non disponibili: {e}"))?;
        // 248 = 4 × 62: above it a byte would favour the first letters
        out.extend(
            buf.iter().filter(|&&b| b < 248).map(|&b| ABC[usize::from(b % 62)] as char).take(KEY_LEN - out.len()),
        );
    }
    Ok(out)
}

#[cfg(unix)]
fn os_random(buf: &mut [u8]) -> io::Result<()> {
    fs::File::open("/dev/urandom")?.read_exact(buf)
}

#[cfg(windows)]
fn os_random(buf: &mut [u8]) -> io::Result<()> {
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let len = u32::try_from(buf.len()).map_err(io::Error::other)?;
    // SAFETY: the buffer is valid for `len` bytes; no algorithm handle with the system's generator
    let status =
        unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), len, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status >= 0 { Ok(()) } else { Err(io::Error::other(format!("BCryptGenRandom: {status:#x}"))) }
}

/// What `help_flags` notes when the build's --api-key-file takes `#` lines as comments (b13435
/// says so in its --help; an older build would take a comment for a key).
pub const KEY_FILE_COMMENTS: &str = "--api-key-file#";

/// How the keys reach llama-server: a key file (`key_file`) when the build reads one, else the
/// list on --api-key, which `Server::start` moves to LLAMA_API_KEY where the build reads it.
fn key_pairs(keys: &Keys, flags: Option<&Flags>) -> Vec<Pair> {
    let has = |f: &str| flags.is_none_or(|s| s.contains(f));
    if keys.is_empty() {
        return vec![];
    }
    // only a build whose --help names it: an unknown one may not know the flag and refuse to start
    if flags.is_some_and(|s| s.contains("--api-key-file")) {
        let comments = flags.is_some_and(|s| s.contains(KEY_FILE_COMMENTS));
        if let Ok(path) = key_file(keys, comments) {
            return vec![("--api-key-file".into(), Some(ps(&path)))];
        }
    }
    if !has("--api-key") {
        return vec![];
    }
    vec![("--api-key".into(), Some(keys.all().join(",")))]
}

/// The key file's text: one key per line, the general ones first. The first line is the key
/// Corral itself uses (`server::address` reads it), so a client's name goes above its key except
/// for the very first one, where it follows it.
pub fn key_file_text(keys: &Keys, comments: bool) -> String {
    let mut out = String::new();
    for k in &keys.general {
        out += &format!("{k}\n");
    }
    for (name, key) in &keys.clients {
        let first = out.is_empty();
        if comments && !first {
            out += &format!("# {name}\n");
        }
        out += &format!("{key}\n");
        if comments && first {
            out += &format!("# ^ {name}\n");
        }
    }
    out
}

/// <data>/run/keys/<hash of the text>.txt, private: the same keys, the same file, never
/// rewritten (a starting server may be reading it). Files no running server names go once old.
pub fn key_file(keys: &Keys, comments: bool) -> io::Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let text = key_file_text(keys, comments);
    let dir = crate::server::run_dir().join("keys");
    fs::create_dir_all(&dir)?;
    owner_only(&dir)?; // the names are hashes of keys
    let hash: String = Sha256::digest(text.as_bytes()).iter().take(10).map(|b| format!("{b:02x}")).collect();
    let path = dir.join(format!("{hash}.txt"));
    if fs::read_to_string(&path).is_ok_and(|t| t == text) {
        // still wanted: not one of the old ones `clean_key_files` removes
        let _ = fs::File::options().append(true).open(&path).and_then(|f| f.set_modified(SystemTime::now()));
        return Ok(path);
    }
    // a temporary file of this call's own: two threads may write the same keys at once
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!("{hash}.tmp-{}-{n}", std::process::id()));
    write_private(&tmp, &text)?;
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        // Windows: renaming over a file another thread has open fails; that one wrote the same
        if !fs::read_to_string(&path).is_ok_and(|t| t == text) {
            return Err(e);
        }
    }
    clean_key_files(&dir, &crate::server::running_now().iter().flat_map(|r| r.cmd.clone()).collect::<Vec<_>>());
    Ok(path)
}

/// Make folder `dir` (and what it holds) reachable by the current user only: mode 0700 on Unix; on
/// Windows a protected DACL with one entry, full control for the current user, inherited by the
/// files (a folder outside the user's profile would otherwise inherit "Users: read" from C:\).
pub fn owner_only(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
    }
    #[cfg(windows)]
    {
        owner_only_dacl(dir)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = dir;
        Ok(())
    }
}

#[cfg(windows)]
fn owner_only_dacl(dir: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::Authorization::{SE_FILE_OBJECT, SetNamedSecurityInfoW};
    use windows_sys::Win32::Security::{
        ACL, ACL_REVISION, AddAccessAllowedAceEx, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, GetLengthSid,
        GetTokenInformation, InitializeAcl, OBJECT_INHERIT_ACE, PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
    // SAFETY: plain Win32 calls on buffers sized as the calls ask; the token handle is closed
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
        let mut user = vec![0u64; (len as usize).div_ceil(8).max(1)]; // 8-aligned for TOKEN_USER
        let ok = GetTokenInformation(token, TokenUser, user.as_mut_ptr().cast(), len, &mut len);
        let err = io::Error::last_os_error();
        CloseHandle(token);
        if ok == 0 {
            return Err(err);
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        // ACL header (8) + ACCESS_ALLOWED_ACE without its SidStart (8) + the SID
        let acl_len = 8 + 8 + GetLengthSid(sid) + 8;
        let mut acl = vec![0u64; (acl_len as usize).div_ceil(8)];
        let pacl = acl.as_mut_ptr().cast::<ACL>();
        if InitializeAcl(pacl, acl_len, ACL_REVISION) == 0
            || AddAccessAllowedAceEx(
                pacl,
                ACL_REVISION,
                OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
                FILE_ALL_ACCESS,
                sid,
            ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let status = SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            pacl,
            std::ptr::null(),
        );
        if status != 0 { Err(io::Error::from_raw_os_error(status as i32)) } else { Ok(()) }
    }
}

/// Remove the key files older than a day that no running server's command line (`in_use`) names.
fn clean_key_files(dir: &Path, in_use: &[String]) {
    let day = Duration::from_secs(86_400);
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = e.path();
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() > day);
        if old && !in_use.iter().any(|a| Path::new(a) == path) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Free-form arguments ("extra") as pairs: a flag takes the next word as its value unless that
/// is another flag (negative numbers are values).
// ponytail: guesses from the shape of the words, not from the build's --help
pub fn extra_pairs(extra: &str) -> Vec<Pair> {
    let is_flag = |w: &str| w.starts_with('-') && w.len() > 1 && w.parse::<f64>().is_err();
    let mut out: Vec<Pair> = vec![];
    for w in shell_split(extra) {
        if is_flag(&w) {
            out.push((w, None));
        } else if let Some(last) = out.last_mut()
            && last.1.is_none()
        {
            last.1 = Some(w); // the value of the flag just before
        } // else a stray value with no flag before it: llama-server would refuse it anyway
    }
    out
}

/// -lm/--load-mode values as the flags of builds from before it existed.
fn legacy_load(v: &str) -> Option<&'static [&'static str]> {
    Some(match v {
        "auto" | "mmap" => &[],
        "none" => &["--no-mmap"],
        "mlock" => &["--no-mmap", "--mlock"],
        "mmap+mlock" => &["--mlock"],
        "dio" => &["--direct-io"],
        _ => return None,
    })
}

/// Can this build express the field at all? (None = flags unknown: assume yes.)
pub fn supported(f: &Field, flags: Option<&Flags>) -> bool {
    let Some(s) = flags else { return true };
    let legacy: &[&str] = if f.key == "load_mode" { &["--no-mmap", "--mlock"] } else { &[] };
    match f.flag {
        Opt(spec) => spec.split('|').chain(legacy.iter().copied()).any(|x| s.contains(x)),
        Toggle(on, off) => s.contains(on) || s.contains(off),
        Flag::No if f.key == "usage" => s.contains("--embeddings"),
        Flag::No => true,
    }
}

/// The hosts whose GPUs the preset uses (its "rpc" field: names separated by commas or spaces).
pub fn rpc_hosts(p: &Preset) -> Vec<String> {
    let mut hosts: Vec<String> = vec![];
    for name in p.get("rpc").map_or("", String::as_str).split([',', ' ']) {
        let name = name.trim();
        // a name starting with - would reach ssh as an option
        if !name.is_empty() && !name.starts_with('-') && !hosts.iter().any(|h| h == name) {
            hosts.push(name.to_string());
        }
    }
    hosts
}

/// Reject values llama-server would refuse; empty = server default (always fine).
pub fn check(key: &str, v: &str) -> Result<(), String> {
    let int = |x: &str| x.parse::<i64>().is_ok();
    let pair = |o: &str| o.split_once('=').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty());
    let ok = match key {
        _ if v.is_empty() => true,
        "ngl" | "ngld" => v == "auto" || v == "all" || int(v),
        "ts" => v.split(',').all(|x| x.trim().parse::<f64>().is_ok()), // e.g. 3,1
        "fit_target" => v.split(',').all(|x| x.trim().parse::<u64>().is_ok()), // MiB, one per GPU or one for all
        "ot" => v.split(',').all(pair),                                // pattern=buffer,…
        _ if INTS.contains(&key) => int(v),
        _ if FLOATS.contains(&key) => v.parse::<f64>().is_ok(),
        _ => true,
    };
    if ok { Ok(()) } else { Err(trf!("invalid value: {v}", "valore non valido: {v}")) }
}

// -- flags of a build ------------------------------------------------------------------------

pub type Flags = HashSet<String>;

static RE_FLAG: LazyLock<Regex> = re!(r"(?:^|[\s,])(--?[A-Za-z][A-Za-z0-9-]*)");
static RE_ENV: LazyLock<Regex> = re!(r"\(env: ([A-Z][A-Z0-9_]*)\)");
type FlagCache = HashMap<PathBuf, (Option<SystemTime>, Arc<Flags>)>;
static FLAG_CACHE: LazyLock<Mutex<FlagCache>> = LazyLock::new(Mutex::default);

/// Every flag spelling in a `--help` text and the environment variables its options read
/// ("(env: LLAMA_API_KEY)"), minus the options it says were removed.
pub fn help_flags(help: &str) -> Flags {
    let mut out = Flags::new();
    let mut entry: Vec<String> = vec![]; // spellings of the option being read
    let mut removed = false; // its description says it's gone
    for line in help.lines() {
        if line.starts_with('-') {
            // a new option starts: keep the previous one unless it was removed
            if !removed {
                out.extend(entry.drain(..));
            }
            entry = RE_FLAG.captures_iter(line).map(|m| m[1].to_string()).collect();
            removed = false;
        }
        entry.extend(RE_ENV.captures_iter(line).map(|m| m[1].to_string()));
        if line.contains("comments") && entry.iter().any(|f| f == "--api-key-file") {
            entry.push(KEY_FILE_COMMENTS.into());
        }
        removed |= line.contains("has been removed");
    }
    if !removed {
        out.extend(entry);
    }
    out
}

fn mtime(binary: &Path) -> Option<SystemTime> {
    fs::metadata(binary).and_then(|m| m.modified()).ok()
}

/// Flags already read for this binary (never blocks; None = not read yet / unreadable).
pub fn cached_flags(binary: &Path) -> Option<Arc<Flags>> {
    let cache = FLAG_CACHE.lock().ok()?;
    let (t, f) = cache.get(binary)?;
    (*t == mtime(binary)).then(|| f.clone())
}

/// Flags this binary accepts, from its `--help` (cached per path and mtime, so a rebuild is
/// read again). Blocking the first time (~10 ms); None = no usable help, nothing is filtered.
pub fn supported_flags(binary: &Path) -> Option<Arc<Flags>> {
    if let Some(f) = cached_flags(binary) {
        return Some(f);
    }
    let out = capture(Command::new(binary).arg("--help"), Duration::from_secs(20)).ok()?;
    let f = Arc::new(help_flags(&(out.stdout + &out.stderr)));
    if !f.contains("--help") {
        return None;
    }
    FLAG_CACHE.lock().ok()?.insert(binary.into(), (mtime(binary), f.clone()));
    Some(f)
}

// -- GGUF header -------------------------------------------------------------------------------

/// What the GGUF metadata says about the model's shape.
#[derive(Debug, PartialEq)]
pub struct Gguf {
    pub arch: String,
    pub layers: u32,
    pub experts: u32, // 0 = dense
    pub ctx: u32,     // training context (0 = not in the header)
}

/// `general.architecture`, `<arch>.block_count`, `.expert_count` and `.context_length` of a GGUF file
/// (the first part of a split model holds the metadata).
pub fn gguf_info(p: &Path) -> Option<Gguf> {
    gguf_read(&mut io::BufReader::new(fs::File::open(p).ok()?))
}

pub fn gguf_read(r: &mut impl Read) -> Option<Gguf> {
    let mut g = Gguf { arch: String::new(), layers: 0, experts: 0, ctx: 0 };
    let key = |g: &Gguf, k: &str, what: &str| !g.arch.is_empty() && k.strip_prefix(g.arch.as_str()) == Some(what);
    gguf_walk(r, &mut |m| match m {
        Ask::Want(k, t) => {
            (k == "general.architecture" && t == 8)
                || (matches!(t, 4 | 5)
                    && ["block_count", "expert_count", "context_length"].iter().any(|w| key(&g, k, &format!(".{w}"))))
        }
        Ask::Got(k, v) => {
            match v {
                Meta::Str(a) if k == "general.architecture" => g.arch = a,
                Meta::Int(n) => {
                    let n = u32::try_from(n).unwrap_or(0);
                    if key(&g, k, ".block_count") {
                        g.layers = n;
                    } else if key(&g, k, ".expert_count") {
                        g.experts = n;
                    } else {
                        g.ctx = n;
                    }
                }
                _ => {}
            }
            g.layers > 0 && g.experts > 0 && g.ctx > 0 // all there: stop reading
        }
    })?;
    (!g.arch.is_empty()).then_some(g)
}

/// What a draft model must share with the model it drafts for: the tokenizer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vocab {
    pub arch: String,
    /// tokenizer.ggml.model ("gpt2", "llama", …) and .pre (the pre-tokenizer, "qwen2", …)
    pub model: String,
    pub pre: String,
    /// tokens in the vocabulary
    pub size: u64,
    pub layers: u32,
}

/// The tokenizer facts of a GGUF file (see `Vocab`); reads the header up to the token list.
pub fn gguf_vocab(p: &Path) -> Option<Vocab> {
    gguf_vocab_read(&mut io::BufReader::new(fs::File::open(p).ok()?))
}

pub fn gguf_vocab_read(r: &mut impl Read) -> Option<Vocab> {
    let mut v = Vocab::default();
    gguf_walk(r, &mut |m| match m {
        Ask::Want(k, _) => {
            matches!(
                k,
                "general.architecture" | "tokenizer.ggml.model" | "tokenizer.ggml.pre" | "tokenizer.ggml.tokens"
            ) || (!v.arch.is_empty() && k.strip_prefix(v.arch.as_str()) == Some(".block_count"))
        }
        Ask::Got(k, m) => {
            match (k, m) {
                ("general.architecture", Meta::Str(s)) => v.arch = s,
                ("tokenizer.ggml.model", Meta::Str(s)) => v.model = s,
                ("tokenizer.ggml.pre", Meta::Str(s)) => v.pre = s,
                ("tokenizer.ggml.tokens", Meta::Len(n)) => v.size = n,
                (_, Meta::Int(n)) => v.layers = u32::try_from(n).unwrap_or(0),
                _ => {}
            }
            v.size > 0 // the token list comes after the rest of the tokenizer's keys
        }
    })?;
    (!v.arch.is_empty()).then_some(v)
}

/// A metadata value as far as Corral reads them: integers and booleans, strings, an array's length.
#[derive(Debug, PartialEq)]
enum Meta {
    Int(i64),
    Str(String),
    Len(u64),
    Other,
}

/// What `gguf_walk` asks its visitor: whether it wants a key's value (key, type), then the value
/// (true = stop reading).
enum Ask<'a> {
    Want(&'a str, u32),
    Got(&'a str, Meta),
}

/// Arrays of arrays nest at most this deep (llama.cpp writes one level), and hold at most this many
/// elements (a vocabulary has ~260k): a crafted file can't exhaust the stack or keep us busy.
const GGUF_DEPTH: u32 = 4;
const GGUF_LEN: u64 = 1 << 26;

/// Read the key/values of a GGUF header, asking `visit` which ones it wants. None = not a GGUF
/// (v2+), or a malformed or truncated header before the visitor was done.
fn gguf_walk(r: &mut impl Read, visit: &mut dyn FnMut(Ask) -> bool) -> Option<()> {
    fn n<const N: usize>(r: &mut impl Read) -> Option<[u8; N]> {
        let mut b = [0; N];
        r.read_exact(&mut b).ok().map(|_| b)
    }
    fn u32_(r: &mut impl Read) -> Option<u32> {
        n::<4>(r).map(u32::from_le_bytes)
    }
    fn u64_(r: &mut impl Read) -> Option<u64> {
        n::<8>(r).map(u64::from_le_bytes)
    }
    fn skip(r: &mut impl Read, len: u64) -> Option<()> {
        (io::copy(&mut r.take(len), &mut io::sink()).ok()? == len).then_some(())
    }
    fn string(r: &mut impl Read) -> Option<String> {
        let len = u64_(r)?;
        if len > 1 << 20 {
            return None;
        }
        let mut b = vec![0; len as usize];
        r.read_exact(&mut b).ok()?;
        Some(String::from_utf8_lossy(&b).into_owned())
    }
    // value types: 0 u8, 1 i8, 2 u16, 3 i16, 4 u32, 5 i32, 6 f32, 7 bool, 8 string, 9 array, 10 u64, 11 i64, 12 f64
    fn width(t: u32) -> Option<u64> {
        Some(match t {
            0 | 1 | 7 => 1,
            2 | 3 => 2,
            4..=6 => 4,
            10..=12 => 8,
            _ => return None,
        })
    }
    /// An array's header (element type, length), within the bounds.
    fn array(r: &mut impl Read) -> Option<(u32, u64)> {
        let (et, len) = (u32_(r)?, u64_(r)?);
        (len <= GGUF_LEN).then_some((et, len))
    }
    fn skip_value(r: &mut impl Read, t: u32, depth: u32) -> Option<()> {
        match t {
            8 => {
                let len = u64_(r)?;
                skip(r, len)
            }
            9 if depth < GGUF_DEPTH => {
                let (et, len) = array(r)?;
                match width(et) {
                    Some(w) => skip(r, w.checked_mul(len)?),
                    None => (0..len).try_for_each(|_| skip_value(r, et, depth + 1)),
                }
            }
            9 => None,
            t => skip(r, width(t)?),
        }
    }
    fn read_value(r: &mut impl Read, t: u32) -> Option<Meta> {
        let int = |b: &[u8], signed: bool| {
            let mut x = [0u8; 8];
            x[..b.len()].copy_from_slice(b);
            let u = u64::from_le_bytes(x);
            if signed && b.len() < 8 && b[b.len() - 1] & 0x80 != 0 {
                (u | (u64::MAX << (8 * b.len()))) as i64 // sign-extend
            } else {
                u as i64
            }
        };
        Some(match t {
            0 | 7 => Meta::Int(int(&n::<1>(r)?, false)),
            1 => Meta::Int(int(&n::<1>(r)?, true)),
            2 => Meta::Int(int(&n::<2>(r)?, false)),
            3 => Meta::Int(int(&n::<2>(r)?, true)),
            4 => Meta::Int(int(&n::<4>(r)?, false)),
            5 => Meta::Int(int(&n::<4>(r)?, true)),
            10 | 11 => Meta::Int(int(&n::<8>(r)?, true)),
            8 => Meta::Str(string(r)?),
            9 => {
                let (et, len) = array(r)?;
                match width(et) {
                    Some(w) => skip(r, w.checked_mul(len)?)?,
                    None => (0..len).try_for_each(|_| skip_value(r, et, 1))?,
                }
                Meta::Len(len)
            }
            t => {
                skip(r, width(t)?)?;
                Meta::Other
            }
        })
    }
    if &n::<4>(r)? != b"GGUF" || u32_(r)? < 2 {
        return None;
    }
    let (_tensors, kvs) = (u64_(r)?, u64_(r)?);
    for _ in 0..kvs {
        let (key, t) = (string(r)?, u32_(r)?);
        if visit(Ask::Want(&key, t)) {
            let v = read_value(r, t)?;
            if visit(Ask::Got(&key, v)) {
                break;
            }
        } else {
            skip_value(r, t, 0)?;
        }
    }
    Some(())
}

/// llama-fit-params' verdict on what fits in memory with the preset's memory settings.
pub struct Fit {
    pub ok: bool,
    pub breakdown: Vec<String>, // per-device table
    pub verdict: Vec<String>,   // "projected …", "will leave …", "cannot …"
    pub tail: Vec<String>,      // last stderr lines when it failed
    pub fitted: String,         // adapted arguments, e.g. "-c 32768 -ngl 99"
}

/// Ask llama-fit-params (same build, same memory settings) what fits. Blocking: run it in a thread.
pub fn fit_params(inst: &Install, model: &Path, preset: &Preset) -> Result<Fit, String> {
    let fp = installs::binary(inst, "llama-fit-params");
    if !fp.is_file() {
        return Err(tr!("this install has no llama-fit-params", "questa installazione non ha llama-fit-params").into());
    }
    let flags = supported_flags(&fp); // fit-params has its own flag set: build_cmd filters by it
    let (p, keys) = fit_input(preset, flags.as_deref());
    let mut cmd = build_cmd(&fp, model, &p, Some(&keys));
    cmd.extend(["-lv".into(), "4".into()]);
    let out = capture(Command::new(&cmd[0]).args(&cmd[1..]), Duration::from_secs(180))?;
    let lines = |pred: &dyn Fn(&str) -> Option<String>| out.stderr.lines().filter_map(pred).collect::<Vec<_>>();
    let tail: Vec<String> = out.stderr.lines().map(String::from).collect();
    Ok(Fit {
        ok: out.ok,
        breakdown: lines(&|l| l.split_once("common_memory_breakdown_print: ").map(|x| x.1.to_string())),
        verdict: lines(&|l| {
            let hit = l.contains("common_params_fit_impl:")
                && (l.contains("projected") || l.contains("will leave") || l.contains("cannot"));
            hit.then(|| l.split_once(": ").map_or(l, |x| x.1).to_string())
        }),
        tail: if out.ok { vec![] } else { tail[tail.len().saturating_sub(5)..].to_vec() },
        fitted: out.stdout.trim().to_string(),
    })
}

/// What llama-fit-params gets for `p`: the memory settings, plus the mmproj and the draft model when
/// this build of it takes them (`flags`: its --help); when it doesn't, their size is added to the
/// VRAM it must leave free (-fitt, 1024 MiB by default), so the estimate keeps room for them.
pub fn fit_input(p: &Preset, flags: Option<&Flags>) -> (Preset, Vec<&'static str>) {
    let mut keys = MEMORY_KEYS.to_vec();
    let mut p = p.clone();
    let mut extra_mib = 0;
    for key in ["mmproj", "draft"] {
        let Some(v) = p.get(key).filter(|v| !v.is_empty()) else { continue };
        let takes = flags.is_some() && FIELDS.iter().any(|f| f.key == key && supported(f, flags));
        if takes {
            keys.push(key);
        } else {
            extra_mib += model_size(Path::new(v)).div_ceil(1 << 20);
        }
    }
    if extra_mib > 0 {
        let base = p.get("fit_target").filter(|v| !v.is_empty()).map_or("1024", String::as_str);
        let each: Vec<String> =
            base.split(',').map(|x| (x.trim().parse::<u64>().unwrap_or(1024) + extra_mib).to_string()).collect();
        p.insert("fit_target".into(), each.join(","));
    }
    (p, keys)
}

/// Copy llama-fit-params' `-c N -ngl N [-ts a,b] [-ot "pattern=buffer,…"]` into the preset
/// (for MoE models -ot is where it puts the experts that don't fit); false = nothing to apply.
pub fn apply_fit(preset: &mut Preset, fitted: &str) -> bool {
    let words = shell_split(fitted);
    let mut any = false;
    // each known flag with the word after it: an unknown flag in between can't shift the pairs
    for pair in words.windows(2) {
        let key = match pair[0].as_str() {
            "-c" => "ctx",
            "-ngl" => "ngl",
            "-ts" => "ts",
            "-ot" => "ot",
            _ => continue,
        };
        let value = &pair[1];
        preset.insert(key.into(), if key == "ngl" { ngl_word(value) } else { value.clone() });
        any = true;
    }
    any
}

/// llama.cpp's -ngl encoding (common/arg.cpp): -1 = auto, <= -2 = all, else a layer count.
/// llama-fit-params prints -1 when it left ngl alone (everything fits) and -2 for "all".
pub fn ngl_word(n: &str) -> String {
    match n.parse::<i64>() {
        Ok(-1) => "auto".into(),
        Ok(i) if i < -1 => "all".into(),
        _ => n.to_string(),
    }
}

/// First port from `port` on that can be bound on `host` (None = can't tell, e.g. bad host).
pub fn free_port(host: &str, port: u16) -> Option<u16> {
    first_bindable(port, |p| std::net::TcpListener::bind((host, p)).map(drop))
}

/// The first of `port`..`port`+100 that `bind` takes. In use, or "access denied" (Windows' answer
/// for a port a system service holds exclusively), means taken: try the next; any other error
/// means none will do.
pub fn first_bindable(port: u16, bind: impl Fn(u16) -> std::io::Result<()>) -> Option<u16> {
    use std::io::ErrorKind::{AddrInUse, PermissionDenied};
    for p in port..=port.saturating_add(100) {
        match bind(p) {
            Ok(()) => return Some(p),
            Err(e) if matches!(e.kind(), AddrInUse | PermissionDenied) => continue,
            Err(_) => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const GEN: &str = "Abcdefghij0123456789Abcdefghij0123456789";

    #[test]
    fn keys_hold_a_general_one_and_each_clients() {
        let k = Keys::parse(&format!("main, second ,phone={GEN},,Open WebUI={GEN}x"));
        assert_eq!(k.general, ["main", "second"]);
        assert_eq!(k.clients.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["phone", "Open WebUI"]);
        assert_eq!(k.of_client("open-webui"), Some(format!("{GEN}x").as_str()), "names compare loosely");
        assert_eq!(k.of_client("aider"), None);
        assert_eq!(k.all().len(), 4);
        assert_eq!(Keys::parse(&k.value()), k, "the value reads back the same");
        // keys a user typed stay whole: base64 padding, a short value after "="
        let odd = format!("bad name!={GEN}");
        for plain in ["c2VjcmV0==", "abc=", "sk-proj=short", odd.as_str()] {
            assert_eq!(Keys::parse(plain).general, [plain], "{plain}");
        }
        assert!(Keys::parse("").is_empty() && Keys::parse(" , ").is_empty());
    }

    #[test]
    fn client_keys_are_added_renamed_and_revoked() {
        let mut k = Keys::default();
        let key = k.add(" aider ").unwrap();
        assert_eq!((key.len(), k.clients[0].0.as_str()), (KEY_LEN, "aider"));
        assert!(key.chars().all(|c| c.is_ascii_alphanumeric()));
        let other = k.add("phone").unwrap();
        assert_ne!(key, other, "random");
        assert!(k.add("Aider").is_err(), "taken");
        assert!(k.add("no,comma").is_err() && k.add("").is_err() && k.add(&"x".repeat(33)).is_err());
        assert!(k.rename("phone", "aider").is_err(), "taken");
        k.rename("phone", "tablet").unwrap();
        k.rename("tablet", "Tablet").unwrap(); // its own name, another case
        k.revoke("aider");
        assert_eq!(k.clients, [("Tablet".to_string(), other.clone())]);
        assert_eq!(Keys::parse(&k.value()).of_client("tablet"), Some(other.as_str()));
        // the letters come out evenly enough: no byte value favours the first ones
        let many: String = (0..20).map(|_| new_key().unwrap()).collect();
        let distinct: HashSet<char> = many.chars().collect();
        assert!(distinct.len() > 50, "{distinct:?}");
    }

    #[test]
    fn the_key_file_names_its_clients_and_corral_reads_its_first_line() {
        let k = Keys { general: vec!["main".into()], clients: vec![("phone".into(), GEN.into())] };
        assert_eq!(key_file_text(&k, true), format!("main\n# phone\n{GEN}\n"));
        assert_eq!(key_file_text(&k, false), format!("main\n{GEN}\n"));
        let only = Keys { general: vec![], clients: vec![("phone".into(), GEN.into())] };
        assert_eq!(key_file_text(&only, true), format!("{GEN}\n# ^ phone\n"), "the first line is a key");
        let path = key_file(&k, true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), key_file_text(&k, true));
        assert_eq!(key_file(&k, true).unwrap(), path, "the same keys, the same file");
        assert_ne!(key_file(&only, true).unwrap(), path);
        let cmd = vec!["srv".to_string(), "--api-key-file".into(), ps(&path)];
        assert_eq!(crate::server::address(&cmd).1, "main", "Corral's own calls use the general key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        // old files no running server names go; the others stay
        let dir = std::env::temp_dir().join(format!("corral-keyfiles-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (old, used, new) = (dir.join("old.txt"), dir.join("used.txt"), dir.join("new.txt"));
        let long_ago = SystemTime::now() - Duration::from_secs(3 * 86_400);
        for p in [&old, &used, &new] {
            fs::write(p, "k\n").unwrap();
        }
        for p in [&old, &used] {
            fs::File::options().append(true).open(p).unwrap().set_modified(long_ago).unwrap();
        }
        clean_key_files(&dir, &["--api-key-file".into(), ps(&used)]);
        assert_eq!((old.exists(), used.exists(), new.exists()), (false, true, true));
        let _ = fs::remove_dir_all(dir);
    }

    /// The key folder is the user's alone on Windows too, also outside the profile, where C:\
    /// hands "Users: read" down (R2-8). CORRAL_ACL_ROOT picks where to try (e.g. C:\somewhere).
    #[cfg(windows)]
    #[test]
    fn the_key_folder_is_the_users_alone() {
        let root = std::env::var_os("CORRAL_ACL_ROOT").map_or_else(std::env::temp_dir, PathBuf::from);
        let dir = root.join(format!("corral-acl-{}", std::process::id()));
        fs::create_dir_all(dir.join("keys")).unwrap();
        let file = dir.join("keys").join("old.txt");
        fs::write(&file, "k\n").unwrap();
        owner_only(&dir.join("keys")).unwrap();
        fs::write(dir.join("keys").join("new.txt"), "k\n").unwrap();
        let user = std::env::var("USERNAME").unwrap().to_lowercase();
        for p in [dir.join("keys"), file, dir.join("keys").join("new.txt")] {
            let out = Command::new("icacls").arg(&p).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
            eprintln!("{text}");
            let aces: Vec<&str> = text.lines().take_while(|l| !l.trim().is_empty()).collect();
            assert_eq!(aces.len(), 1, "one entry only: {text}");
            assert!(aces[0].contains(&format!("\\{user}:")) && aces[0].contains("(f)"), "{text}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_build_whose_help_wasnt_read_gets_the_keys_as_a_list() {
        // an unknown build may lack --api-key-file and refuse to start (R2-9)
        let p = Preset::from([("api_key".to_string(), format!("main,phone={GEN}"))]);
        assert_eq!(args(&p, None, None), ["--api-key".to_string(), format!("main,{GEN}")]);
    }

    #[test]
    fn keys_reach_llama_server_in_a_file_when_the_build_reads_one() {
        let help = "--api-key KEY      API key\n                   (env: LLAMA_API_KEY)\n\
                    --api-key-file FNAME   path to file containing API keys, one per line; lines starting with a\n\
                                           hash are treated as comments (default: none)\n";
        let flags = help_flags(help);
        assert!(flags.contains("--api-key-file") && flags.contains(KEY_FILE_COMMENTS));
        let p = Preset::from([("api_key".to_string(), format!("main,phone={GEN}"))]);
        let args = args(&p, None, Some(&flags));
        assert_eq!(args[0], "--api-key-file");
        let text = fs::read_to_string(&args[1]).unwrap();
        assert_eq!(text, format!("main\n# phone\n{GEN}\n"));
        assert!(!args.iter().any(|a| a.contains("main") || a.contains(GEN)), "no key on the command line");
        // a build without the file: the list, which Server::start moves to LLAMA_API_KEY
        let old = help_flags("--api-key KEY      API key\n                   (env: LLAMA_API_KEY)\n");
        assert_eq!(args_of(&p, &old), ["--api-key".to_string(), format!("main,{GEN}")]);
        // an older --api-key-file that doesn't say it skips comments: none written
        let plain = help_flags("--api-key-file FNAME   path to file containing API keys\n");
        assert_eq!(fs::read_to_string(&args_of(&p, &plain)[1]).unwrap(), format!("main\n{GEN}\n"));
        assert!(args_of(&Preset::new(), &flags).is_empty(), "no keys, no flag");
    }

    fn args_of(p: &Preset, flags: &Flags) -> Vec<String> {
        args(p, None, Some(flags))
    }

    #[test]
    fn a_presets_keys_are_stored_in_its_api_key() {
        let mut state = State::default();
        let model = Path::new("/m/Keyed-Q4_K_M.gguf");
        let mut k = keys_of(&state, model, "default");
        assert!(k.is_empty());
        k.general.push("main".into());
        k.add("phone").unwrap();
        set_keys(&mut state, model, "default", &k);
        assert_eq!(keys_of(&state, model, "default"), k);
        assert!(get_named(&state, model, "default")["api_key"].starts_with("main,phone="));
    }
}
