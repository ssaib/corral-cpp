//! llama-server processes run by Corral (logic only; the screens are in `dashboard`).
//!
//! The server writes straight into its log file and a thread tails that file, so the dashboard
//! is the same for a server started now and for one re-adopted after Corral restarted. Each
//! server has its own process group (Windows: its own hidden console): the terminal's Ctrl+C or
//! hang-up never reaches it, and it can outlive Corral when asked to ("lascia attivo
//! all'uscita"). A state file per server in <data>/run/ lets the next Corral find it again.
//! Limit: an adopted server is not our child, so its end is noticed when its process goes (the
//! pid checked against the process's start, see `common::process_mark`) and its exit code is
//! unknown.
//!
//! A server on another computer (`Server::remote`) is the same to the screens: its HTTP API
//! comes through an ssh tunnel, its log and GPUs through the same ssh connection (see `remote`).

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::Served;
use crate::common::*;
use crate::dashboard::{Dashboard, Info};
use crate::fleet::alerts::{self, Kind};
use crate::fleet::history::{self, Recorder};
use crate::fleet::supervise::{self, Shared, Source, Supervisor};
use crate::gpu::{self, Gpu};
use crate::installs::{self, Install};
use crate::remote::{self, Link, RpcLink, Running};
use crate::router;

// ponytail: one fixed grace per server on a quit signal, sized for Windows' ~5 s console-close
// budget (there it is a kill anyway); servers stop one after another, so N of them can take N x 3 s
const QUIT_GRACE: Duration = Duration::from_secs(3);

pub fn run_dir() -> PathBuf {
    BASE.join("run")
}

/// <data>/run/<pid>.json: a server running on this computer, for the next Corral and for `corral
/// status` / `stop`. Written whole (a temporary file renamed over it), so a reader never sees half.
///
/// Who stops it when a Corral quits: only its `owner`, the Corral process that started it, and
/// only if it isn't kept. A Corral that adopts it (started by another Corral, by `corral start
/// --foreground`, by a service) never stops it on quit; an explicit stop (the s key, `corral
/// stop`) always works. One exception: an adopted server that isn't kept and whose owner is
/// verifiably gone (a Corral that was killed, or the ssh hang-up that leaves the servers for the
/// next one) was left behind: the adopter takes it over and becomes its owner. A run file without
/// an owner (written before owners were recorded) is nobody's: never stopped on quit.
#[derive(Default, Serialize, Deserialize)]
pub struct RunFile {
    pub pid: u32,
    pub base: String,
    pub api_key: String,
    pub log: PathBuf,
    pub started: u64, // unix time
    pub keep: bool,
    pub info: Info,
    /// the Corral process that started it (0 = not recorded) and its mark (see `process_mark`)
    #[serde(default)]
    pub owner: u32,
    #[serde(default)]
    pub owner_mark: u64,
    /// the server process's own mark: its pid may name another program once it ended (0 = unknown)
    #[serde(default)]
    pub mark: u64,
    /// its command line as started (an API key may be on it: the file is private), for another
    /// Corral to tell which files it uses; empty in run files written before
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cmd: Vec<String>,
    /// its owner is a `corral start --foreground` (a service, usually), which stays with it
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub foreground: bool,
}

// -- live metrics ------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    pub id: usize,
    pub n_ctx: u64,
    pub used: u64,    // tokens in the slot's context (prompt + generated while busy)
    pub decoded: u64, // tokens generated so far by the running task
    pub busy: bool,
}

/// One poll of the server's HTTP API (and of the GPUs).
#[derive(Clone, Default)]
pub struct Metrics {
    pub health: String, // "ok", "caricamento", "" = no answer
    pub slots: Vec<Slot>,
    pub prom: BTreeMap<String, f64>, // /metrics without the "llamacpp:" prefix (empty = not enabled)
    pub gpus: Vec<Gpu>,
    pub vram: Option<u64>, // MiB used by this server's process and its children (nvidia-smi)
    /// the same per process: a router's models are its child processes (None = not reported)
    pub vram_pids: BTreeMap<u32, Option<u64>>,
    /// router mode: its models (GET /models and its events) and the /metrics of the loaded ones
    pub models: Vec<crate::router::Status>,
    /// router mode: where the models' states come from
    pub source: Source,
    /// bytes of RAM the server's own process holds (None: not known, or not on this computer)
    pub ram: Option<u64>,
    /// bytes of RAM this computer has available now (the shared sampler's)
    pub ram_free: Option<u64>,
    /// router mode: what its supervisor noticed (model id, what)
    pub alerts: Vec<(String, Kind)>,
}

fn get(base: &str, key: &str, path: &str) -> ureq::Request {
    let r = HTTP.get(&format!("{base}{path}")).timeout(Duration::from_secs(2));
    if key.is_empty() { r } else { r.set("Authorization", &format!("Bearer {key}")) }
}

/// POST a JSON body to the local server; the error carries the server's message.
pub fn post_json(base: &str, key: &str, path: &str, body: Value, timeout: Duration) -> Result<Value, String> {
    let mut r = HTTP.post(&format!("{base}{path}")).timeout(timeout);
    if !key.is_empty() {
        r = r.set("Authorization", &format!("Bearer {key}"));
    }
    match r.send_json(body) {
        Ok(resp) => resp.into_json().map_err(|e| e.to_string()),
        Err(ureq::Error::Status(code, resp)) => {
            let text = resp.into_string().unwrap_or_default();
            let v: Option<Value> = serde_json::from_str(&text).ok();
            let msg = v.as_ref().and_then(|v| v["error"]["message"].as_str()).map_or(text.clone(), String::from);
            Err(format!("HTTP {code}: {}", clip(msg.trim(), 200)))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Prometheus text: `llamacpp:name value` lines.
pub fn parse_prom(text: &str) -> BTreeMap<String, f64> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let (k, v) = l.split_once(' ')?;
            Some((k.trim_start_matches("llamacpp:").to_string(), v.trim().parse().ok()?))
        })
        .collect()
}

/// /slots: `n_past` where the build reports it, else prompt + decoded tokens of the running task.
pub fn parse_slots(v: &Value) -> Vec<Slot> {
    let n = |v: &Value, k: &str| v[k].as_u64().unwrap_or(0);
    v.as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let busy = s["is_processing"].as_bool().unwrap_or(false);
            let decoded = if busy { n(&s["next_token"][0], "n_decoded") } else { 0 };
            let running = if busy { n(s, "n_prompt_tokens") + decoded } else { 0 };
            Slot {
                id: n(s, "id") as usize,
                n_ctx: n(s, "n_ctx"),
                used: s["n_past"].as_u64().unwrap_or(running),
                decoded,
                busy,
            }
        })
        .collect()
}

/// GPUs a host lends over RPC: its name, and what its Corral last sent (see `remote::RpcLink`).
type Lent = (String, Arc<Mutex<(Vec<Gpu>, Option<u64>)>>);

/// The GPUs, the MiB a server holds in all and per process, the RAM available (see `Metrics`).
type GpuView = (Vec<Gpu>, Option<u64>, BTreeMap<u32, Option<u64>>, Option<u64>);

/// This computer's GPUs (the shared `gpu::sample`) and those the hosts in `lent` lend, named
/// after their host; the MiB the server holds count its child processes' and the RPC servers'.
fn all_gpus(pid: u32, lent: &[Lent]) -> GpuView {
    let sample = gpu::sample();
    let ram_free = sample.ram_free;
    let mut all = sample.gpus.clone();
    let (mut mine, per) = sample.held(pid);
    for (host, shared) in lent {
        let (theirs, held) = lock(shared).clone();
        for g in theirs {
            all.push(Gpu { host: host.clone(), ..g });
        }
        if let Some(h) = held {
            mine = Some(mine.unwrap_or(0) + h);
        }
    }
    (all, mine, per, ram_free)
}

/// What /health says: "ok", "caricamento" (the model is loading), "errore", "" (no answer).
pub fn health_of(base: &str, key: &str) -> &'static str {
    match get(base, key, "/health").call() {
        Ok(_) => "ok",
        Err(ureq::Error::Status(503, _)) => "caricamento",
        Err(ureq::Error::Status(..)) => "errore",
        Err(_) => "",
    }
}

/// What a poller watches besides the API: the server's process (0 / not local: none to read)
/// and, for a router, what its supervisor shares with the screens.
struct Watch {
    pid: u32,
    local: bool,
    fleet: Arc<Shared>,
    /// how often its models' /metrics may be read (see `supervise::metrics_every`)
    metrics_every: Option<Duration>,
}

/// Every second: /health, /slots, /metrics (a router: its supervisor, see `fleet::supervise`);
/// every 2 s the GPUs from `gpus_now` (this computer's, or the last a host sent) and the RAM its
/// process holds. Stops when `on` turns false.
fn poller(
    base: String,
    key: String,
    router: bool,
    watch: Watch,
    gpus_now: impl Fn() -> GpuView,
    on: Arc<AtomicBool>,
    tx: Sender<Metrics>,
) {
    let mut gpu: GpuView = Default::default();
    let mut ram = None;
    let mut last_gpu: Option<Instant> = None;
    // created at the first answer: its events thread would only knock on a closed door before
    let mut sup: Option<Supervisor> = None;
    let api = supervise::Http::new(&base, &key, watch.local);
    // an endpoint this server doesn't offer (404/501: disabled or not in the build): stop asking
    let mut has_slots = true;
    let mut has_metrics = true;
    while on.load(Ordering::Relaxed) {
        let t = Instant::now();
        let health = health_of(&base, &key);
        let mut m = Metrics { health: health.into(), ..Metrics::default() };
        if last_gpu.is_none_or(|l| l.elapsed() >= Duration::from_secs(2)) {
            gpu = gpus_now();
            ram = if watch.local && watch.pid != 0 { process_ram(watch.pid) } else { None };
            last_gpu = Some(Instant::now());
        }
        if health == "ok" && router {
            let s = sup.get_or_insert_with(|| {
                let mut s = Supervisor::new(&base, &key, watch.pid, watch.local, watch.fleet.clone(), true);
                s.metrics_every = watch.metrics_every;
                s
            });
            m.alerts = s.tick(Instant::now(), &api, &gpu.2);
            (m.models, m.source) = (s.models.clone(), s.source);
        } else if health == "ok" {
            if has_slots {
                match get(&base, &key, "/slots").call() {
                    Ok(r) => m.slots = r.into_json().map(|v| parse_slots(&v)).unwrap_or_default(),
                    Err(ureq::Error::Status(404 | 501, _)) => has_slots = false,
                    Err(_) => {}
                }
            }
            if has_metrics {
                match get(&base, &key, "/metrics").call() {
                    Ok(r) => m.prom = parse_prom(&r.into_string().unwrap_or_default()),
                    Err(ureq::Error::Status(404 | 501, _)) => has_metrics = false,
                    Err(_) => {}
                }
            }
        }
        (m.gpus, m.vram, m.vram_pids, m.ram_free) = gpu.clone();
        m.ram = ram;
        if tx.send(m).is_err() {
            return;
        }
        thread::sleep(Duration::from_secs(1).saturating_sub(t.elapsed()));
    }
}

/// One look at the server of run file `r`, as its poller would take it: for a one-shot command
/// (`fleet::probe`). `sample`: the GPUs now.
pub fn probe_metrics(r: &RunFile, sample: &gpu::Sample) -> Metrics {
    let health = health_of(&r.base, &r.api_key);
    let mut m = Metrics { health: health.into(), ..Metrics::default() };
    let (vram, per) = sample.held(r.pid);
    if health == "ok" && r.info.router {
        let api = supervise::Http::new(&r.base, &r.api_key, true);
        let mut sup = Supervisor::new(&r.base, &r.api_key, r.pid, true, Arc::default(), false);
        sup.metrics_every = supervise::metrics_every(&r.cmd, true); // not every 2 s of a `corral top`
        sup.tick(Instant::now(), &api, &per);
        (m.models, m.source) = (sup.models.clone(), Source::Polling);
    } else if health == "ok" {
        if let Ok(resp) = get(&r.base, &r.api_key, "/slots").call() {
            m.slots = resp.into_json().map(|v| parse_slots(&v)).unwrap_or_default();
        }
        if let Ok(resp) = get(&r.base, &r.api_key, "/metrics").call() {
            m.prom = parse_prom(&resp.into_string().unwrap_or_default());
        }
    }
    (m.gpus, m.vram, m.vram_pids, m.ram_free) = (sample.gpus.clone(), vram, per, sample.ram_free);
    m.ram = process_ram(r.pid);
    m
}

/// A log longer than this is not replayed whole (a server adopted after days): its start, which
/// says how it loaded, then its last `LOG_TAIL` bytes.
const LOG_HEAD: u64 = 64 << 10;
const LOG_TAIL: u64 = 256 << 10;

/// Lines appended to `path` (a partial last line waits for its newline). Skips the "# …" header.
/// A long file: its first `LOG_HEAD` bytes, a line that says how much was skipped, and only the
/// last `LOG_TAIL` bytes from the first whole line.
pub(crate) fn tail(path: PathBuf, on: Arc<AtomicBool>, tx: Sender<String>) {
    follow_log(path, on, tx, None);
}

/// `tail`, and `caught_up` turns true once what the file held when it started was sent.
fn follow_log(path: PathBuf, on: Arc<AtomicBool>, tx: Sender<String>, caught_up: Option<Arc<AtomicBool>>) {
    let Ok(mut f) = File::open(&path) else { return };
    let len = f.metadata().map_or(0, |m| m.len());
    let mut first = true;
    if len > LOG_HEAD + LOG_TAIL {
        let mut head = vec![];
        let _ = (&mut f).take(LOG_HEAD).read_to_end(&mut head);
        let whole = head.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1); // a cut last line waits
        for line in String::from_utf8_lossy(&head[..whole]).lines() {
            let header = first && line.starts_with("# ");
            first = false;
            if !header && tx.send(line.trim_end().to_string()).is_err() {
                return;
            }
        }
        let skipped = (len - LOG_TAIL - whole as u64) >> 10;
        let _ = tx.send(trf!("… {skipped} KiB of log skipped …", "… {skipped} KiB di log saltati …"));
        if f.seek(SeekFrom::Start(len - LOG_TAIL)).is_err() {
            return;
        }
    }
    let mut reader = BufReader::new(f);
    let mut buf = vec![];
    if !first {
        let _ = reader.read_until(b'\n', &mut buf); // the read began halfway through a line
        buf.clear();
    }
    while on.load(Ordering::Relaxed) {
        match reader.read_until(b'\n', &mut buf) {
            Ok(_) if buf.ends_with(b"\n") => {
                let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                buf.clear();
                let header = first && line.starts_with("# "); // Corral's "# date  command" line
                first = false;
                if !header && tx.send(line).is_err() {
                    return;
                }
            }
            // end of the file, or half a line: wait for the server to write more
            Ok(_) => {
                if let Some(c) = &caught_up {
                    c.store(true, Ordering::Relaxed);
                }
                thread::sleep(Duration::from_millis(100))
            }
            Err(_) => return,
        }
    }
}

// -- command lines --------------------------------------------------------------------------------

/// The value given to `flag` (`--flag v` or `--flag=v`); the last one wins, as in llama-server.
pub fn flag_value(cmd: &[String], flag: &str) -> Option<String> {
    let mut value = None;
    for (i, arg) in cmd.iter().enumerate() {
        if arg == flag {
            value = cmd.get(i + 1).cloned();
        } else if let Some(v) = arg.strip_prefix(flag).and_then(|rest| rest.strip_prefix('=')) {
            value = Some(v.to_string());
        }
    }
    value
}

/// Move `--api-key KEY` from the command line to LLAMA_API_KEY: `ps` shows every user the
/// command line of every process, the environment only to its owner.
pub fn key_to_env(cmd: &mut Vec<String>, env: &mut Vec<(String, String)>) {
    let Some(key) = flag_value(cmd, "--api-key") else { return };
    let old = std::mem::take(cmd); // rebuilt below without the key
    let mut args = old.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--api-key" {
            args.next(); // its value goes too
        } else if !arg.starts_with("--api-key=") {
            cmd.push(arg);
        }
    }
    env.push(("LLAMA_API_KEY".into(), key));
}

/// The command line as the log's first line shows it: a key still on it (a build that doesn't
/// read LLAMA_API_KEY, or one whose --help wasn't read) becomes •••.
pub fn command_for_log(cmd: &[String]) -> String {
    let mut shown = cmd.to_vec();
    for i in 0..shown.len() {
        if shown[i] == "--api-key" && i + 1 < shown.len() {
            shown[i + 1] = "•••".into();
        } else if shown[i].starts_with("--api-key=") {
            shown[i] = "--api-key=•••".into();
        }
    }
    shell_join(&shown)
}

/// The address and the API key a client here uses for a server run with `cmd`: from the final
/// command line, so --host/--port/--api-key given among the extra arguments count (the last one
/// wins, as in llama-server). One key of a list ("k1,k2"), or the first in --api-key-file.
pub fn address(cmd: &[String]) -> (String, String) {
    let host = flag_value(cmd, "--host").unwrap_or_else(|| "127.0.0.1".into());
    let port = flag_value(cmd, "--port").unwrap_or_else(|| "8080".into()); // llama-server's default
    let key = match (flag_value(cmd, "--api-key"), flag_value(cmd, "--api-key-file")) {
        (Some(list), _) => list.split(',').map(str::trim).find(|k| !k.is_empty()).unwrap_or_default().to_string(),
        (None, Some(file)) => {
            // relative to the server's folder, where it runs (see `Server::start`)
            let text = fs::read_to_string(BASE.join(file)).unwrap_or_default();
            text.lines().map(str::trim).find(|k| !k.is_empty()).unwrap_or_default().to_string()
        }
        (None, None) => String::new(),
    };
    (format!("http://{}", endpoint(&host, &port)), key)
}

/// Other computers can reach it (it doesn't listen on a loopback address) and it asks no API key.
pub fn exposed_without_key(cmd: &[String]) -> bool {
    let host = flag_value(cmd, "--host").unwrap_or_else(|| "127.0.0.1".into());
    let local = host == "localhost" || host == "::1" || host.starts_with("127.") || host.ends_with(".sock");
    let has_key = flag_value(cmd, "--api-key").is_some() || flag_value(cmd, "--api-key-file").is_some();
    !local && !has_key
}

// -- what to run ----------------------------------------------------------------------------------

/// A server ready to start, the same for the screens and for `corral start`.
#[derive(Clone)]
pub struct Launch {
    pub cmd: Vec<String>,
    pub env: Vec<(String, String)>,
    pub info: Info,
    /// warnings for the user: the port moved, other computers can reach it without a key
    pub notes: Vec<String>,
}

/// The ports of the servers in run/: one still loading may not listen yet.
fn ports_in_use() -> Vec<u16> {
    running_now().iter().filter_map(|r| r.base.rsplit(':').next()?.parse().ok()).collect()
}

/// The first port from `port` that is free on `host` and not in `taken`.
pub(crate) fn pick_port(host: &str, port: u16, taken: &[u16]) -> Option<u16> {
    let mut from = port;
    loop {
        let free = crate::preset::free_port(host, from)?;
        if !taken.contains(&free) {
            return Some(free);
        }
        from = free.checked_add(1).filter(|&p| p <= port.saturating_add(200))?;
    }
}

/// The first free port from `port` on `host`, and a note when it isn't `port` itself.
fn free_port_note(host: &str, port: &str) -> Option<(u16, String)> {
    let port: u16 = port.parse().ok()?;
    let free = pick_port(host, port, &ports_in_use())?;
    let note = trf!(
        "port {port} is taken on {host}: using {free} (for this launch only)",
        "porta {port} occupata su {host}: uso la {free} (solo per questo avvio)"
    );
    (free != port).then_some((free, note))
}

/// How a client on this computer reaches a server listening on `host`: the "any address" ones
/// through the loopback, as an address (on Windows "localhost" tries ::1 first, and a refused
/// connection there takes the whole 2 s of a /health); an IPv6 address in brackets, as URLs want it.
pub fn endpoint(host: &str, port: &str) -> String {
    let host = match host.trim() {
        "" | "0.0.0.0" => "127.0.0.1",
        "::" | "[::]" => "[::1]",
        h => h,
    };
    if host.contains(':') && !host.starts_with('[') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

/// llama-server for `model` with the preset values `p` (the port moves if it's taken).
/// `version`: the install's llama.cpp version, for the dashboard ("" = not known yet).
pub fn model_launch(inst: &Install, version: &str, model: &Path, values: &Preset) -> Launch {
    let mut p = values.clone();
    let mut notes = vec![];
    if let Some((free, note)) = free_port_note(&p["host"], &p["port"]) {
        p.insert("port".into(), free.to_string());
        notes.push(note);
    }
    let or = |v: &str, alt: &str| if v.is_empty() { alt.to_string() } else { v.to_string() };
    let ctx_size = if p["ctx"] == "0" { tr!("model", "modello").into() } else { p["ctx"].clone() };
    let slots = if p["np"] == "-1" { "auto".into() } else { p["np"].clone() };
    let info = Info {
        alias: p["alias"].clone(),
        model: ps(model),
        mmproj: p["mmproj"].clone(),
        endpoint: endpoint(&p["host"], &p["port"]),
        install: inst.name.clone(),
        backend: inst.backend.clone(),
        version: or(version, "…"),
        settings: vec![
            ("ngl".into(), p["ngl"].clone()),
            ("ctx".into(), ctx_size),
            ("fit".into(), p["fit"].clone()),
            ("flash".into(), p["fa"].clone()),
            ("kv".into(), format!("{}/{}", p["ctk"], p["ctv"])),
            ("slot".into(), slots),
            ("device".into(), or(&p["device"], "auto")),
        ],
        router: false,
        host: String::new(),
    };
    let srv = installs::server(inst);
    crate::preset::supported_flags(&srv); // blocking once per build: build_cmd then drops what it doesn't know
    let cmd = crate::preset::build_cmd(&srv, model, &p, None);
    let named = saved_preset_named(model, values);
    if exposed_without_key(&cmd) {
        notes.push(
            tr!(
                "reachable from other computers without an API key: set one in the preset",
                "raggiungibile da altri computer senza API key: impostane una nel preset"
            )
            .into(),
        );
    }
    let mut launch = Launch { cmd, env: vec![], info, notes };
    name_preset(&mut launch, &named);
    launch
}

/// The name of the saved preset of `model` whose values are `p`, the selected one first ("" =
/// none: a draft not saved, a benchmark's values): every way a model is started (the interface's
/// too) records which preset it runs. From state.json as saved: the screens save it before a start.
fn saved_preset_named(model: &Path, p: &Preset) -> String {
    let text = fs::read_to_string(BASE.join("state.json")).unwrap_or_default();
    serde_json::from_str::<State>(&text).map(|state| preset_named(&state, model, p)).unwrap_or_default()
}

/// The preset of `model` in `state` whose values are `p`, the selected one first ("" = none).
pub fn preset_named(state: &State, model: &Path, p: &Preset) -> String {
    let selected = crate::preset::preset_name(state, model);
    let mut names = std::iter::once(selected).chain(crate::preset::preset_names(state, model));
    names.find(|n| crate::preset::get_named(state, model, n) == *p).unwrap_or_default()
}

/// The router of multi-model profile `name` (the port moves if it's taken); writes its INI.
pub fn profile_launch(state: &State, inst: &Install, version: &str, name: &str) -> Result<Launch, String> {
    let mut prof =
        state.routers.get(name).cloned().ok_or(trf!("profile «{name}» not found", "profilo «{name}» non trovato"))?;
    let mut notes = vec![];
    let o = router::opts(&prof);
    if let Some((free, note)) = free_port_note(&o["host"], &o["port"]) {
        prof.opts.insert("port".into(), free.to_string());
        notes.push(note);
    }
    let cmd = router::prepare(state, name, &prof, inst)?;
    notes.extend(router::launch_notes(state, &prof));
    let o = router::opts(&prof);
    let info = Info {
        alias: name.into(),
        model: router::count(prof.models.len()),
        mmproj: String::new(),
        endpoint: endpoint(&o["host"], &o["port"]),
        install: inst.name.clone(),
        backend: inst.backend.clone(),
        version: if version.is_empty() { "…".into() } else { version.into() },
        settings: vec![
            (tr!("models", "modelli").into(), prof.models.len().to_string()),
            (tr!("together", "insieme").into(), o["models_max"].clone()),
        ],
        router: true,
        host: String::new(),
    };
    if exposed_without_key(&cmd) {
        notes.push(
            tr!(
                "reachable from other computers without an API key: set one in the profile's options",
                "raggiungibile da altri computer senza API key: impostane una nelle opzioni del profilo"
            )
            .into(),
        );
    }
    Ok(Launch { cmd, env: router::env(), info, notes })
}

/// Point `launch` at the GPUs that `links` lend: --rpc with their tunnels here, an "rpc" line in
/// the dashboard, and a note for a host with another llama.cpp build than this one's `version`.
/// Err: this build of llama-server has no RPC.
pub fn add_rpc(launch: &mut Launch, links: &[RpcLink], version: &str) -> Result<(), String> {
    if links.is_empty() {
        return Ok(());
    }
    let flags = crate::preset::cached_flags(Path::new(&launch.cmd[0]));
    if flags.as_ref().is_some_and(|f| !f.contains("--rpc")) {
        return Err(tr!(
            "this llama.cpp build has no RPC: use a release, or build it again (installs)",
            "questa build di llama.cpp non ha l'RPC: usa una release, o ricompilala (installazioni)"
        )
        .into());
    }
    // an explicit list of devices leaves out every device it doesn't name, the lent ones too:
    // they are RPC0, RPC1, … in the order of --rpc
    let lent: usize = links.iter().map(|l| l.devices.len()).sum();
    if let Some(i) = launch.cmd.iter().position(|a| a == "-dev")
        && let Some(list) = launch.cmd.get_mut(i + 1)
        && list != "none"
    {
        for n in 0..lent {
            list.push_str(&format!(",RPC{n}"));
        }
    }
    let endpoints: Vec<String> = links.iter().map(|l| format!("127.0.0.1:{}", l.port)).collect();
    launch.cmd.push("--rpc".into());
    launch.cmd.push(endpoints.join(","));
    let hosts: Vec<&str> = links.iter().map(|l| l.host.as_str()).collect();
    launch.info.settings.push(("rpc".into(), hosts.join(", ")));
    // "b12347 · 8ca5a80" -> "b12347"
    let build = |v: &str| v.split(" ·").next().unwrap_or(v).trim().to_string();
    let known = |v: &str| !matches!(build(v).as_str(), "" | "…" | "?");
    for l in links {
        if known(version) && known(&l.version) && build(&l.version) != build(version) {
            let (there, here) = (build(&l.version), build(version));
            launch.notes.push(trf!(
                "{}: llama.cpp {there} on the host, {here} here: RPC wants the same version",
                "{}: llama.cpp {there} sull'host, {here} qui: l'RPC vuole la stessa versione",
                l.host
            ));
        }
    }
    Ok(())
}

// -- processes ------------------------------------------------------------------------------------

/// Own process group / hidden console: independent of the terminal and of the other servers.
/// Unix: SIGINT back to its default, as an ignored signal survives exec: a Corral started with it
/// ignored (a script's `corral … &`, a CI runner) would start servers deaf to a graceful stop.
pub(crate) fn detach(c: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
        // SAFETY: signal(2) is async-signal-safe, the only call between fork and exec
        unsafe {
            c.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        std_handles_private();
    }
}

/// Windows hands a new process every handle of its parent marked inheritable, whatever its own
/// stdin/stdout/stderr are: a detached server would hold Corral's own output open (the pipe of
/// `corral start | …`, of `$(corral start …)`, of the ssh that runs `corral start` on this
/// computer for another one) until it ends, and the reader would wait for it. Corral's standard
/// handles stop being inheritable (std duplicates them for a child that inherits them on purpose,
/// so those still work).
#[cfg(windows)]
pub(crate) fn std_handles_private() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        let h = unsafe { GetStdHandle(which) };
        if !h.is_null() && h as isize != -1 {
            unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

#[cfg(windows)]
const STD_INPUT_HANDLE: u32 = -10i32 as u32;
#[cfg(windows)]
const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
#[cfg(windows)]
const STD_ERROR_HANDLE: u32 = -12i32 as u32;
#[cfg(windows)]
const HANDLE_FLAG_INHERIT: u32 = 1;

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
    fn SetHandleInformation(h: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
    #[cfg(test)]
    fn GetHandleInformation(h: *mut std::ffi::c_void, flags: *mut u32) -> i32;
}

#[cfg(unix)]
pub(crate) use crate::common::pid_alive;

/// Screens find a server by this id: unlike the pid it stays the same across an automatic restart.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Automatic restarts after a crash: at most this many within the window, then it stays down.
pub const RESTARTS: usize = 3;
pub const RESTART_WINDOW: Duration = Duration::from_secs(300);

/// What `Server::restart` did.
pub enum Restart {
    /// the same launch is running again, with the same id (the screens follow it)
    Started(Box<Server>),
    /// it crashed RESTARTS times within RESTART_WINDOW: it stays down
    GaveUp,
    Failed(String),
}

/// A crash, which an automatic restart answers: an exit code other than 0 from a server that had
/// been up, and that nobody asked to stop (here: `stops`; anyone else, a `corral stop` or this
/// Corral's own stop before: `stop_asked`, see `ask_stop`). One that never came up (a wrong
/// flag, too little memory) would only fail again.
pub(crate) fn crashed(exit: Option<i32>, was_up: bool, stops: u32, stop_asked: bool) -> bool {
    exit.is_some_and(|c| c != 0) && was_up && stops == 0 && !stop_asked
}

/// Whose a run file's server is, for the Corral `me` (pid, mark) that reads it (see `RunFile`).
#[derive(Debug, PartialEq)]
pub(crate) enum Owner {
    /// this Corral started it: it stops it on quit unless kept
    Me,
    /// left behind (its owner is gone, it isn't kept): this Corral becomes its owner
    TakeOver,
    /// another Corral's, a service's, or nobody's: never stopped on quit
    Other,
}

pub(crate) fn owner_of(r: &RunFile, me: (u32, u64), owner_alive: bool) -> Owner {
    // a mark nobody could read leaves the pid alone to decide
    let same_mark = r.owner_mark == me.1 || r.owner_mark == 0 || me.1 == 0;
    if r.owner != 0 && r.owner == me.0 && same_mark {
        Owner::Me
    } else if r.owner != 0 && !r.keep && !owner_alive {
        Owner::TakeOver
    } else {
        Owner::Other
    }
}

/// This Corral, as a run file names its owner.
fn me() -> (u32, u64) {
    (std::process::id(), my_mark())
}

/// What a server on another computer has instead of a process here.
struct Remote {
    host: String,
    ssh: Arc<Mutex<Child>>,     // the tunnel; `corral watch` on the host is at its other end
    ended: Arc<AtomicBool>,     // the host said the server ended
    closed: Arc<AtomicBool>,    // the link is gone (its last lines read)
    errors: Arc<Mutex<String>>, // what ssh said: why the link dropped
    served: Vec<Served>,        // a router's models as clients see them
    keys: Option<String>,       // its API keys as stored there (None: an older host's Corral)
}

pub struct Server {
    pub id: u64,
    pub dash: Dashboard,
    pub pid: u32,
    pub base: String, // http://host:port
    pub api_key: String,
    pub keep: bool,                   // leave it running when Corral exits
    pub stops: u32,                   // stop requests so far (the second one kills)
    child: Option<Arc<Mutex<Child>>>, // shared with the quit stop
    _quit: Option<QuitGuard>,         // a quit signal stops it (None when it doesn't: see stops_on_quit)
    owned: bool,                      // this Corral is its owner (see `RunFile`)
    stop_asked: bool,                 // someone asked it to stop (see `ask_stop`), read when it ended
    lost: u32,                        // polls in a row with no answer
    lines: Receiver<String>,
    polls: Receiver<Metrics>,
    tailing: Arc<AtomicBool>,
    polling: Arc<AtomicBool>,
    run: RunFile,
    launch: Option<Launch>, // what started it, to start it again (None = adopted)
    was_up: bool,           // /health answered ok at least once
    restarts: Vec<Instant>, // the automatic restarts so far
    remote: Option<Remote>, // None = it runs on this computer
    rpc: Vec<RpcLink>,      // the hosts whose GPUs it uses (their links close after it stops)
    fleet: Arc<Shared>,     // what a router's supervisor shares with the screens
    rules: BTreeMap<String, crate::router::Rule>, // a router's rules, applied while in charge
    in_charge: Option<(bool, Instant)>, // `in_charge`, and when it was last checked
    caught_up: Arc<AtomicBool>, // its log as it was when adopted has been read: alerts from now on
    born: Instant,
    recorder: Recorder,
    recorded: Option<Instant>,
    /// the history counts from here: an adopted server's log, read back, is seeded first (see `record`)
    seeded: bool,
}

/// A router's models, loaded and unloaded on the user's behalf from any thread: an unload asked
/// here is not taken for an eviction, and a pinned model stays unloaded until loaded again.
#[derive(Clone)]
pub struct ModelControl {
    base: String,
    key: String,
    fleet: Arc<Shared>,
    /// the router's process here (0: on another computer, no hold file to write)
    pid: u32,
}

impl ModelControl {
    pub fn load(&self, id: &str) -> Result<(), String> {
        router::load(&self.base, &self.key, id)?;
        if self.pid != 0 {
            set_hold(self.pid, id, false);
        }
        Ok(())
    }

    /// The Corral in charge of the router, maybe another one, learns from the hold file that it
    /// was on purpose (see `hold_path`).
    pub fn unload(&self, id: &str) -> Result<(), String> {
        lock(&self.fleet.asked).insert(id.into(), Instant::now());
        if self.pid != 0 {
            set_hold(self.pid, id, true);
        }
        router::unload(&self.base, &self.key, id)
    }
}

/// Mark the launch with the name of the preset it runs (a line of the dashboard's settings,
/// kept in the run file: `Info::preset`), what `corral restart` starts again.
pub fn name_preset(launch: &mut Launch, name: &str) {
    launch.info.settings.retain(|(k, _)| k != "preset");
    if !name.is_empty() {
        launch.info.settings.push(("preset".into(), name.into()));
    }
}

impl Server {
    /// Start the launch's llama-server with its output in a new file under logs/; adds --metrics
    /// when the build knows it (the dashboard's LIVE panel reads it). `rpc`: the links to the
    /// hosts whose GPUs it uses (see `add_rpc`), kept as long as the server.
    pub fn start(launch: &Launch, rpc: Vec<RpcLink>) -> Result<Self, String> {
        let mut cmd = launch.cmd.clone();
        let mut env = launch.env.clone();
        let flags = crate::preset::cached_flags(Path::new(&cmd[0]));
        let has_metrics = flags.as_ref().is_none_or(|f| f.contains("--metrics"));
        if has_metrics && !cmd.iter().any(|a| a == "--metrics") {
            cmd.push("--metrics".into());
        }
        // one start at a time, here and in any other Corral: the port is checked free, then taken
        let turn = StartTurn::take();
        let moved = claim_port(&mut cmd);
        let (base, api_key) = address(&cmd);
        // unknown build (no --help read): the key stays on the command line rather than risk a
        // server that ignores the variable and asks no key at all
        let reads_key_from_env = flags.as_ref().is_some_and(|f| f.contains("LLAMA_API_KEY"));
        if reads_key_from_env {
            key_to_env(&mut cmd, &mut env);
        }
        let port = flag_value(&cmd, "--port").unwrap_or_default();
        let (log_path, mut log) = new_log(&port).map_err(|(p, e)| format!("{}: {e}", p.display()))?;
        let err = |e: io::Error| format!("{}: {e}", log_path.display());
        writeln!(log, "# {}  {}", stamp(), command_for_log(&cmd)).map_err(err)?;
        let mut c = Command::new(&cmd[0]);
        c.args(&cmd[1..]).envs(env.iter().map(|(k, v)| (k, v))).current_dir(&*BASE).stdin(Stdio::null());
        c.stdout(log.try_clone().map_err(err)?).stderr(log);
        detach(&mut c);
        let child = c.spawn().map_err(|e| trf!("can't start {}: {e}", "impossibile avviare {}: {e}", cmd[0]))?;
        let pid = child.id();
        let mut info = launch.info.clone();
        info.endpoint = base.trim_start_matches("http://").to_string();
        let (owner, owner_mark) = me();
        let run = RunFile {
            pid,
            base,
            api_key,
            log: log_path,
            started: unix_now(),
            keep: false,
            info,
            owner,
            owner_mark,
            mark: process_mark(pid).unwrap_or(0),
            cmd: cmd.clone(),
            foreground: false,
        };
        let lent: Vec<Lent> = rpc.iter().map(|l| (l.host.clone(), l.gpus())).collect();
        let mut s = Self::new(run, Some(child), lent, true);
        s.launch = Some(launch.clone());
        s.rpc = rpc;
        s.save();
        drop(turn); // its run file is there: the next start sees its port taken
        if let Some(note) = moved {
            s.dash.feed(&format!("0.00.000.000 W corral {note}"));
        }
        Ok(s)
    }

    fn new(run: RunFile, child: Option<Child>, lent: Vec<Lent>, owned: bool) -> Self {
        let tailing = Arc::new(AtomicBool::new(true));
        let (tx, lines) = mpsc::channel();
        let (path, on) = (run.log.clone(), tailing.clone());
        // started here: every line is new; adopted: what the log held already is history
        let fresh = child.is_some();
        let caught_up = Arc::new(AtomicBool::new(fresh));
        let caught = caught_up.clone();
        thread::spawn(move || follow_log(path, on, tx, Some(caught)));
        let pid = run.pid;
        let mut s = Self::assemble(run, child, None, lines, tailing, owned, move || all_gpus(pid, &lent));
        (s.caught_up, s.dash.replaying, s.seeded) = (caught_up, !fresh, fresh);
        s
    }

    /// A server from a run file another Corral (or this one, earlier) wrote: see `RunFile` for
    /// whose it becomes.
    fn adopted(mut run: RunFile) -> Self {
        let owner_alive = run.owner != 0 && same_process(run.owner, run.owner_mark);
        let owner = owner_of(&run, me(), owner_alive);
        if owner == Owner::TakeOver {
            (run.owner, run.owner_mark) = me();
        }
        let s = Self::new(run, None, vec![], owner != Owner::Other);
        if owner == Owner::TakeOver {
            s.save();
        }
        s
    }

    /// A `corral start --foreground` that finds its server running already (a service started
    /// again after its Corral died, or a server started earlier by `corral start`): it becomes this
    /// process's, as if started here: its rules applied here, stopped when this process is told to
    /// quit, its end this process's exit. None: someone alive looks after it and doesn't leave it
    /// running past themselves (an interface's server not kept, another service's).
    pub fn take_on(mut run: RunFile) -> Option<Self> {
        let me = me();
        let owner_alive =
            run.owner != 0 && (run.owner, run.owner_mark) != me && same_process(run.owner, run.owner_mark);
        if owner_alive && (!run.keep || run.foreground) {
            return None;
        }
        (run.owner, run.owner_mark, run.keep, run.foreground) = (me.0, me.1, false, true);
        let mut s = Self::new(run, None, vec![], true);
        s._quit = s.quit_guard();
        s.save();
        Some(s)
    }

    /// A server on another computer, reached through `link` (see `remote::link`); `r` is what its
    /// host says about it. Its run file stays on the host, and quitting Corral here only closes
    /// the tunnel: `stop` asks the host to stop it.
    pub fn remote(host: &str, r: &Running, link: Link) -> Self {
        let mut info = r.info.clone();
        info.endpoint = format!("127.0.0.1:{}", link.port);
        info.host = host.into();
        let run = RunFile {
            pid: r.pid,
            base: format!("http://127.0.0.1:{}", link.port),
            api_key: link.hello["key"].as_str().unwrap_or_default().to_string(),
            log: PathBuf::from(format!("{host}:{}", r.log)), // shown only
            started: r.started,
            keep: true,
            info,
            ..RunFile::default()
        };
        let remote = Remote {
            host: host.into(),
            ssh: Arc::new(Mutex::new(link.ssh)),
            ended: link.ended,
            closed: link.closed,
            errors: link.errors,
            served: r.served.clone(),
            keys: link.hello["keys"].as_str().map(String::from),
        };
        let gpus = link.gpus;
        // the log comes through the link: no file here to tail
        let tailing = Arc::new(AtomicBool::new(true));
        let mut s = Self::assemble(run, None, Some(remote), link.lines, tailing, false, move || {
            let (all, mine) = lock(&gpus).clone();
            (all, mine, BTreeMap::new(), None)
        });
        s.dash.replaying = true; // the host sends the log's last lines first
        s
    }

    /// The parts every server has: the poller of its HTTP API, its dashboard, its quit guard.
    fn assemble(
        run: RunFile,
        child: Option<Child>,
        remote: Option<Remote>,
        lines: Receiver<String>,
        tailing: Arc<AtomicBool>,
        owned: bool,
        gpus_now: impl Fn() -> GpuView + Send + 'static,
    ) -> Self {
        let child = child.map(|c| Arc::new(Mutex::new(c)));
        let polling = Arc::new(AtomicBool::new(true));
        let (tx, polls) = mpsc::channel();
        let (base, key, router, on) = (run.base.clone(), run.api_key.clone(), run.info.router, polling.clone());
        let fleet = Arc::new(Shared::default());
        let metrics_every = supervise::metrics_every(&run.cmd, false);
        let watch = Watch { pid: run.pid, local: remote.is_none(), fleet: fleet.clone(), metrics_every };
        thread::spawn(move || poller(base, key, router, watch, gpus_now, on, tx));
        let mut dash = Dashboard::new(run.info.clone(), run.log.clone());
        // an adopted server started before now; checked: the wall clock may be ahead of the
        // monotonic one (clock set after boot), and Instant can't go back past the boot
        let age = Duration::from_secs(unix_now().saturating_sub(run.started));
        dash.t0 = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
        let mut s = Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            dash,
            pid: run.pid,
            base: run.base.clone(),
            api_key: run.api_key.clone(),
            keep: run.keep,
            stops: 0,
            child,
            _quit: None,
            owned,
            stop_asked: false,
            lost: 0,
            lines,
            polls,
            tailing,
            polling,
            run,
            launch: None,
            was_up: false,
            restarts: vec![],
            remote,
            rpc: vec![],
            fleet,
            rules: BTreeMap::new(),
            in_charge: None,
            caught_up: Arc::new(AtomicBool::new(true)),
            born: Instant::now(),
            recorder: Recorder::default(),
            recorded: None,
            seeded: true,
        };
        s._quit = s.quit_guard();
        s
    }

    /// The command line it was started with (None: adopted from a run file written before
    /// Corral recorded it, or a server on another computer).
    pub fn command(&self) -> Option<&[String]> {
        match &self.launch {
            Some(l) => Some(&l.cmd),
            None => (!self.run.cmd.is_empty()).then_some(self.run.cmd.as_slice()),
        }
    }

    /// The preset it was started with ("" = not known: see `name_preset`).
    pub fn preset(&self) -> &str {
        self.run.info.preset()
    }

    /// A router: read the slots of model `id` (None: of none), for a screen that shows them.
    pub fn watch_model(&self, id: Option<String>) {
        *lock(&self.fleet.watched) = id;
    }

    /// A router: load and unload its models (see `ModelControl`).
    pub fn control(&self) -> ModelControl {
        let pid = if self.remote.is_none() { self.pid } else { 0 };
        ModelControl { base: self.base.clone(), key: self.api_key.clone(), fleet: self.fleet.clone(), pid }
    }

    /// A router: Corral's rules for its models (its profile's `rules`), applied while this
    /// Corral is in charge of it.
    pub fn set_rules(&mut self, rules: BTreeMap<String, crate::router::Rule>) {
        self.rules = rules;
        self.share_rules();
    }

    fn share_rules(&mut self) {
        let on = self.dash.info.router && self.in_charge() && !self.rules.is_empty();
        *lock(&self.fleet.rules) = on.then(|| self.rules.clone());
    }

    /// This Corral looks after the server: applies a router's rules, records its alerts and its
    /// history. Its owner; or anyone, once the owner is gone (a kept server outliving its Corral:
    /// several Corrals may then do it at once). Never a server on another computer (its host's
    /// Corral does). Checked again every 30 s.
    pub fn in_charge(&mut self) -> bool {
        if let Some((yes, at)) = self.in_charge
            && at.elapsed() < Duration::from_secs(30)
        {
            return yes;
        }
        let orphan = self.run.owner != 0 && !same_process(self.run.owner, self.run.owner_mark);
        let may = self.remote.is_none() && (self.owned || orphan);
        // one Corral at a time: the charge file says which (see `take_charge`)
        let yes = may && take_charge(self.pid);
        if !yes && self.remote.is_none() {
            release_charge(self.pid); // its owner is back: the charge goes to it
        }
        self.in_charge = Some((yes, Instant::now()));
        yes
    }

    /// What `fleet::items` reads of it.
    pub fn observed<'a>(&'a self, state: &'a State, now: Instant) -> crate::fleet::Observed<'a> {
        crate::fleet::Observed {
            id: self.id,
            pid: self.pid,
            host: self.host().unwrap_or(""),
            dash: &self.dash,
            stopping: self.stops > 0 && self.running(),
            preset: self.preset(),
            state,
            now,
        }
    }

    /// Tell the screens; written to events.jsonl by the Corral in charge.
    fn alert(&mut self, model: &str, kind: Kind) {
        let record = self.in_charge();
        alerts::push(self.host().unwrap_or(""), &self.dash.info.alias.clone(), model, kind, record);
    }

    /// Every few seconds, the history's running totals (see `fleet::history`); a minute that
    /// ended is written. Only by the Corral in charge.
    fn record(&mut self, flush: bool) {
        let due = self.recorded.is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
        // an adopted server's old log is still being read back: what it counts isn't of now
        if !(due || flush) || self.dash.replaying || !self.in_charge() {
            return;
        }
        self.recorded = Some(Instant::now());
        let now = unix_now();
        let alias = self.dash.info.alias.clone();
        if !self.seeded {
            // what the log held when adopted was recorded by whoever was in charge then
            self.seeded = true;
            self.recorder.seed(&alias, "", &self.dash.own_log().totals);
            for (id, log) in &self.dash.per_model {
                self.recorder.seed(&alias, id, &log.totals);
            }
        }
        let mut done = vec![];
        if self.dash.info.router {
            for s in &self.dash.m.models {
                let Some(log) = self.dash.model_log(&s.id) else { continue };
                let measured = s.memory.as_ref().and_then(|m| m.effective.as_ref()).map(|u| u.bytes() >> 20);
                let mib = measured.or_else(|| match (s.vram, s.ram) {
                    (None, None) => None,
                    (v, r) => Some(v.unwrap_or(0) + (r.unwrap_or(0) >> 20)),
                });
                done.extend(self.recorder.observe(now, &alias, &s.id, &log.totals, mib));
            }
        } else {
            let m = &self.dash.m;
            let mib = match (m.vram, m.ram) {
                (None, None) => None,
                (v, r) => Some(v.unwrap_or(0) + (r.unwrap_or(0) >> 20)),
            };
            done.extend(self.recorder.observe(now, &alias, "", &self.dash.own_log().totals.clone(), mib));
        }
        if flush {
            done.extend(self.recorder.roll(now + 60));
        }
        let _ = history::append(&history::dir(), &done);
    }

    /// Quitting this Corral (q, a quit signal, a panic) stops it: it runs here, this Corral is its
    /// owner (see `RunFile`), it isn't kept, and it hasn't ended yet.
    pub fn stops_on_quit(&self) -> bool {
        self.remote.is_none() && self.owned && !self.keep && self.running()
    }

    /// What a quit signal (SIGTERM, SIGHUP, console close: `common::on_quit`) does to it when it
    /// `stops_on_quit`: our child gets the graceful stop, an adopted one (not our child) just the
    /// signal, once its pid is checked to still be that server.
    fn quit_guard(&self) -> Option<QuitGuard> {
        if let Some(r) = &self.remote {
            // the server stays on its host: only the tunnel closes
            let ssh = r.ssh.clone();
            return Some(on_quit(move || {
                let _ = lock(&ssh).kill();
            }));
        }
        if !self.stops_on_quit() {
            return None;
        }
        let (child, pid, mark) = (self.child.clone(), self.pid, self.run.mark);
        Some(on_quit(move || {
            if hung_up() && over_ssh() {
                // the ssh connection dropped, not a decision to stop: the server keeps running in
                // its own process group, and its run file stays for the next Corral to adopt it
                return;
            }
            let gone = match child {
                Some(c) => {
                    stop(&c, QUIT_GRACE);
                    true
                }
                None => stop_not_ours(pid, mark, QUIT_GRACE),
            };
            // one still running keeps its run file: a later Corral, `corral status`, `stop` see it
            if gone {
                forget_run(pid, mark);
            }
        }))
    }

    fn run_path(&self) -> PathBuf {
        run_path(self.pid)
    }

    fn save(&self) {
        if self.remote.is_some() {
            return; // its run file is on its host
        }
        let _ = write_run(&self.run_path(), &self.run); // it holds the API key
    }

    /// Its owner is a `corral start --foreground`, which lives as long as it (see `RunFile`).
    pub fn set_foreground(&mut self) {
        self.run.foreground = true;
        self.save();
    }

    pub fn set_keep(&mut self, keep: bool) {
        if self.remote.is_some() {
            return; // Corral here never stops it on exit anyway
        }
        if self.uses_rpc() {
            return; // the links to the hosts' GPUs end with this Corral, and it with them
        }
        (self.keep, self.run.keep) = (keep, keep);
        // not kept any more, and its owner is gone: whose then, if not this Corral's (see `RunFile`)
        let (owner, owner_mark) = (self.run.owner, self.run.owner_mark);
        if !keep && !self.owned && owner != 0 && !same_process(owner, owner_mark) {
            (self.run.owner, self.run.owner_mark) = me();
            self.owned = true;
        }
        self._quit = None; // the old guard goes first, so at most one per server
        self._quit = self.quit_guard();
        if self.running() {
            self.save();
        }
    }

    pub fn running(&self) -> bool {
        self.dash.exit_code.is_none()
    }

    /// It uses GPUs that other computers lend over RPC.
    pub fn uses_rpc(&self) -> bool {
        !self.rpc.is_empty()
    }

    /// The hosts whose GPUs it uses.
    pub fn lenders(&self) -> Vec<&str> {
        self.rpc.iter().map(|l| l.host.as_str()).collect()
    }

    /// The computer it runs on (None = this one).
    pub fn host(&self) -> Option<&str> {
        self.remote.as_ref().map(|r| r.host.as_str())
    }

    /// A server on another computer: all its API keys as its preset or profile stores them there
    /// (the general ones and each client's, the `preset::Keys` format), for the client configs.
    /// None: on this computer (see the preset), or a host whose Corral doesn't send them.
    pub fn remote_keys(&self) -> Option<&str> {
        self.remote.as_ref().and_then(|r| r.keys.as_deref())
    }

    /// A router on another computer: its models as clients see them (from its host).
    pub fn served(&self) -> &[Served] {
        self.remote.as_ref().map_or(&[], |r| r.served.as_slice())
    }

    /// It is the server of run file `r` (the same process, not just the same pid).
    fn is(&self, r: &RunFile) -> bool {
        let mark = |a: u64, b: u64| a == 0 || b == 0 || a == b;
        self.remote.is_none() && self.pid == r.pid && self.run.started == r.started && mark(self.run.mark, r.mark)
    }

    /// Feed new log lines and metrics to the dashboard; notice the end; tell the alerts, keep
    /// the history, hand the rules on. Call every frame.
    pub fn pump(&mut self) {
        // read before the lines: once it's true, every line of the old log is in the channel
        let caught_up = match &self.remote {
            Some(_) => self.born.elapsed() > Duration::from_secs(3),
            None => self.caught_up.load(Ordering::Relaxed),
        };
        while let Ok(l) = self.lines.try_recv() {
            self.dash.feed(&l);
        }
        if caught_up {
            self.dash.replaying = false;
        }
        while let Ok(mut m) = self.polls.try_recv() {
            self.lost = if m.health.is_empty() { self.lost + 1 } else { 0 };
            self.was_up |= m.health == "ok";
            for (id, kind) in std::mem::take(&mut m.alerts) {
                self.alert(&id, kind);
            }
            self.dash.metrics(m);
        }
        for (id, kind) in self.dash.take_alerts() {
            self.alert(&id, kind);
        }
        if self.dash.info.router {
            // the log knows each model's last request better than its counters
            let mut seen = lock(&self.fleet.log_activity);
            for (id, log) in &self.dash.per_model {
                if let Some(t) = log.last_active {
                    seen.insert(id.clone(), t);
                }
            }
            drop(seen);
            if self.in_charge.is_none_or(|(_, at)| at.elapsed() >= Duration::from_secs(30)) {
                self.share_rules();
            }
        }
        if !self.running() {
            return;
        }
        self.record(false);
        let code = match self.child.as_ref().map(|c| lock(c).try_wait()) {
            Some(Ok(Some(s))) => Some(exit_code(&s)),
            Some(Err(_)) => Some(-1),
            Some(Ok(None)) => return,
            None if self.gone() => None,
            None => return,
        };
        self.polling.store(false, Ordering::Relaxed);
        if self.remote.is_none() {
            self._quit = None; // nothing left to stop: its pid may soon name another program
        }
        match &self.remote {
            // the link dropped before the host said the server ended: it may still run there
            Some(r) if !r.ended.load(Ordering::Relaxed) => {
                let errors = lock(&r.errors).clone();
                let why = errors.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("");
                self.dash.lost(&clip(why, 120));
            }
            Some(_) => self.dash.finished(None),
            None => {
                self.stop_asked |= stop_asked(self.pid, self.run.mark);
                self.dash.finished(code);
                forget_run(self.pid, self.run.mark);
                if crashed(self.dash.exit_code, self.was_up, self.stops, self.stop_asked) {
                    let error = last_error(&self.run.log);
                    self.alert("", Kind::Crashed { code: self.dash.exit_code.unwrap_or(-1), error });
                }
            }
        }
        self.record(true);
    }

    /// First call: graceful (SIGINT, what Ctrl+C does); then kill. Windows: always a kill,
    /// console events can't target one server (llama-server keeps nothing to flush). A kill
    /// takes the processes it started too (a router's models: see `kill_group`).
    pub fn stop(&mut self) {
        if !self.running() {
            return;
        }
        self.stops += 1;
        self.dash.stopping(self.stops);
        if let Some(r) = &self.remote {
            // its host stops it; the end comes back through the link
            let (host, pid, errors) = (r.host.clone(), self.pid, r.errors.clone());
            thread::spawn(move || {
                if let Err(e) = remote::stop(&host, pid) {
                    lock(&errors).push_str(&format!("\n{e}"));
                }
            });
            return;
        }
        if self.stops == 1 {
            ask_stop(self.pid, self.run.mark); // for its owner, if that's another Corral
        }
        #[cfg(windows)]
        if let Some(c) = self.child.as_ref() {
            let mut c = lock(c);
            if matches!(c.try_wait(), Ok(None)) {
                kill_group(self.pid);
            }
            let _ = c.kill();
            return;
        }
        // our child, even ended, keeps its pid until reaped; another's may be someone else now
        if self.child.is_some() || same_process(self.pid, self.run.mark) {
            signal_stop(self.pid, self.stops > 1);
        }
    }

    pub fn log_path(&self) -> &Path {
        &self.run.log
    }

    /// After a crash (see `crashed`), start the same launch again. Answers once per crash; None =
    /// nothing to do.
    pub fn restart(&mut self) -> Option<Restart> {
        let asked = self.stop_asked || stop_asked(self.pid, self.run.mark);
        if !crashed(self.dash.exit_code, self.was_up, self.stops, asked) || quit_requested() {
            return None;
        }
        let launch = self.launch.take()?; // adopted servers have none; taken: one answer per crash
        let recent: Vec<Instant> = self.restarts.iter().copied().filter(|t| t.elapsed() < RESTART_WINDOW).collect();
        if recent.len() >= RESTARTS {
            let error = last_error(&self.run.log);
            self.alert("", Kind::GaveUp { restarts: recent.len(), error });
            return Some(Restart::GaveUp);
        }
        if let Some(l) = self.rpc.iter().find(|l| l.closed()) {
            // likely why it crashed; without that host's GPUs it would only fail again
            return Some(Restart::Failed(trf!(
                "the link to the GPUs of {} dropped",
                "il collegamento alle GPU di {} è caduto",
                l.host
            )));
        }
        let rpc = std::mem::take(&mut self.rpc);
        let mut recent = recent;
        recent.push(Instant::now());
        match self.again(&launch, rpc, recent) {
            Ok(fresh) => Some(Restart::Started(Box::new(fresh))),
            Err(e) => Some(Restart::Failed(e)),
        }
    }

    /// The same launch started again in its place: the same id (the screens follow it), its
    /// rules, the model watched, keep, and the automatic restarts in `restarts`.
    fn again(&mut self, launch: &Launch, rpc: Vec<RpcLink>, restarts: Vec<Instant>) -> Result<Server, String> {
        let mut fresh = Server::start(launch, rpc)?;
        fresh.id = self.id;
        fresh.restarts = restarts;
        fresh.set_rules(self.rules.clone());
        fresh.watch_model(lock(&self.fleet.watched).clone());
        if self.keep {
            fresh.set_keep(true);
        }
        Ok(fresh)
    }

    /// What started it, to start it the same way again: the launch itself, or for a server
    /// adopted from a run file its command line as it was started (its API key back on it, the
    /// router's cache). None: a run file written before Corral recorded it, or another computer's.
    #[allow(dead_code)] // only `restart_now`'s (see there)
    pub fn launch(&self) -> Option<Launch> {
        if let Some(l) = &self.launch {
            return Some(l.clone());
        }
        if self.remote.is_some() || self.run.cmd.is_empty() {
            return None;
        }
        let mut cmd = self.run.cmd.clone();
        let has_key = flag_value(&cmd, "--api-key").is_some() || flag_value(&cmd, "--api-key-file").is_some();
        if !has_key && !self.run.api_key.is_empty() {
            // `start` moved it to the environment: it goes there again
            cmd.extend(["--api-key".into(), self.run.api_key.clone()]);
        }
        let env = if self.run.info.router { router::env() } else { vec![] };
        Some(Launch { cmd, env, info: self.run.info.clone(), notes: vec![] })
    }

    /// A restart the user asked for, with the exact launch (see `launch`), once the old process
    /// has ended (`stop` it first): what `restart` does after a crash, without counting it.
    /// Err: it still runs, it uses other hosts' GPUs whose link dropped, or there's no launch.
    #[allow(dead_code)] // not used yet: the TUI restarts with the recorded preset as saved now, so edits apply
    pub fn restart_now(&mut self) -> Result<Server, String> {
        if self.running() {
            return Err(tr!("it's still running: stop it first", "è ancora attivo: prima fermalo").into());
        }
        let launch = self.launch().ok_or(tr!(
            "how it was started isn't known: start it from its preset",
            "non si sa come era stato avviato: avvialo dal suo preset"
        ))?;
        if let Some(l) = self.rpc.iter().find(|l| l.closed()) {
            return Err(trf!("the link to the GPUs of {} dropped", "il collegamento alle GPU di {} è caduto", l.host));
        }
        let rpc = std::mem::take(&mut self.rpc);
        let restarts = self.restarts.clone();
        self.again(&launch, rpc, restarts)
    }

    /// Someone asked it to stop (this Corral, `corral stop`, another Corral): its end isn't a crash.
    pub fn stop_was_asked(&self) -> bool {
        self.stops > 0 || self.stop_asked || stop_asked(self.pid, self.run.mark)
    }

    fn gone(&mut self) -> bool {
        if let Some(r) = &self.remote {
            return r.closed.load(Ordering::Relaxed);
        }
        match self.child.as_ref() {
            Some(c) => !lock(c).try_wait().is_ok_and(|s| s.is_none()),
            // adopted: its process is gone, or the pid names another program now
            None => !process_alive(&self.run),
        }
    }
}

impl Drop for Server {
    /// Corral closing (or a panic): stop the server if it `stops_on_quit`.
    fn drop(&mut self) {
        self.tailing.store(false, Ordering::Relaxed);
        self.polling.store(false, Ordering::Relaxed);
        if self.running() {
            self.record(true); // the minute so far
        }
        if let Some(r) = &self.remote {
            // the server stays on its host: only the tunnel closes
            let mut ssh = lock(&r.ssh);
            let _ = ssh.kill();
            let _ = ssh.wait();
            return;
        }
        if self.running() && !self.stops_on_quit() {
            release_charge(self.pid); // the next Corral (or another one open now) takes it
            return; // its run file stays: the next Corral adopts it
        }
        if self.running() && !self.gone() {
            self.stop();
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until && !self.gone() {
                thread::sleep(Duration::from_millis(50));
            }
            if !self.gone() {
                self.stop();
            }
        }
        if let Some(c) = self.child.as_ref() {
            let _ = lock(c).wait();
        }
        forget_run(self.pid, self.run.mark);
        release_charge(self.pid);
    }
}

// -- run files --------------------------------------------------------------------------------------

fn run_path(pid: u32) -> PathBuf {
    run_dir().join(format!("{pid}.json"))
}

fn read_run(path: &Path) -> Option<RunFile> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// Write a run file whole: a temporary file (private: it holds the API key), renamed over it.
fn write_run(path: &Path, r: &RunFile) -> io::Result<()> {
    static N: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(path.parent().unwrap_or(&BASE))?;
    let json = serde_json::to_string_pretty(r).map_err(io::Error::other)?;
    let n = N.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp-{}-{n}", std::process::id()));
    write_private(&tmp, &json)?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// The run file of process `pid` (whose mark was `mark`) goes, unless it's another process's by now.
fn remove_run(pid: u32, mark: u64) {
    let path = run_path(pid);
    if read_run(&path).is_none_or(|r| mark == 0 || r.mark == 0 || r.mark == mark) {
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(hold_path(pid)); // its models' holds end with it
    }
}

/// The owner is done with the server: its run file and the stop request go. Others leave the
/// request to the owner (it reads it when it notices the end), or to time (see `live_runs`).
fn forget_run(pid: u32, mark: u64) {
    remove_run(pid, mark);
    let _ = fs::remove_file(stop_path(pid));
    let _ = fs::remove_file(hold_path(pid));
}

/// <data>/run/<pid>.stop: someone asked the server to stop. Its owner, maybe another Corral,
/// reads it when the server ends, so the end isn't taken for a crash and restarted.
fn stop_path(pid: u32) -> PathBuf {
    run_dir().join(format!("{pid}.stop"))
}

/// Leave word that a stop of process `pid` (mark `mark`) was asked for.
fn ask_stop(pid: u32, mark: u64) {
    let _ = fs::create_dir_all(run_dir());
    let _ = fs::write(stop_path(pid), mark.to_string());
}

/// A stop of process `pid` (mark `mark`) was asked for (see `ask_stop`).
fn stop_asked(pid: u32, mark: u64) -> bool {
    let Ok(text) = fs::read_to_string(stop_path(pid)) else { return false };
    // the word left for an older process with the same pid doesn't count
    text.trim().parse::<u64>().is_ok_and(|m| m == 0 || mark == 0 || m == mark)
}

/// <data>/run/<pid>.hold: the router's models someone unloaded on purpose (`corral unload`, the
/// interface), with when (unix time). The Corral in charge of the router reads it: a pinned model
/// held there stays unloaded until it is loaded again, and its unload isn't an eviction.
fn hold_path(pid: u32) -> PathBuf {
    run_dir().join(format!("{pid}.hold"))
}

/// The models held for router `pid` (see `hold_path`): id -> unix time.
pub fn holds(pid: u32) -> BTreeMap<String, u64> {
    let text = fs::read_to_string(hold_path(pid)).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// Model `id` of router `pid` was unloaded on purpose (`hold`) or loaded again (not).
pub fn set_hold(pid: u32, id: &str, hold: bool) {
    let mut all = holds(pid);
    if hold {
        all.insert(id.into(), unix_now());
    } else if all.remove(id).is_none() {
        return;
    }
    let path = hold_path(pid);
    if all.is_empty() {
        let _ = fs::remove_file(path);
        return;
    }
    let _ = fs::create_dir_all(run_dir());
    let tmp = path.with_extension(format!("hold.tmp-{}-{}", std::process::id(), unique()));
    let json = serde_json::to_string(&all).unwrap_or_default();
    if fs::write(&tmp, json).and_then(|()| fs::rename(&tmp, &path)).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// <data>/run/<pid>.charge: which Corral (pid and mark) is in charge of server `pid` (see
/// `Server::in_charge`), so that only one applies its rules and writes its alerts and history.
fn charge_path(pid: u32) -> PathBuf {
    run_dir().join(format!("{pid}.charge"))
}

/// This Corral as a charge file names it.
fn charge_text() -> String {
    let (pid, mark) = me();
    format!("{pid} {mark}")
}

/// Take the charge of server `pid`, or keep it: false when another Corral that still runs has it.
/// One left by a Corral that's gone is taken over.
fn take_charge(pid: u32) -> bool {
    let path = charge_path(pid);
    let mine = charge_text();
    let _ = fs::create_dir_all(run_dir());
    for _ in 0..3 {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => return f.write_all(mine.as_bytes()).is_ok(),
            Err(e) if matches!(e.kind(), io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied) => {
                let seen = fs::read_to_string(&path).unwrap_or_default();
                if seen == mine {
                    return true;
                }
                let mut words = seen.split_whitespace().map(|w| w.parse::<u64>().ok());
                let holder = match (words.next().flatten(), words.next().flatten()) {
                    (Some(p), Some(m)) => u32::try_from(p).ok().map(|p| (p, m)),
                    _ => None,
                };
                let young = fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(5));
                match holder {
                    Some((p, m)) if same_process(p, m) => return false,
                    None if young => return false, // just created, not written yet
                    _ => remove_stale(&path, &seen),
                }
            }
            Err(_) => return false,
        }
    }
    false
}

/// Let the charge of server `pid` go, if this Corral has it.
fn release_charge(pid: u32) {
    let path = charge_path(pid);
    if fs::read_to_string(&path).is_ok_and(|t| t == charge_text()) {
        let _ = fs::remove_file(path);
    }
}

/// The log of a new server: a name nobody else has (two servers started in the same second on
/// the same port: the second gets "-2"), created, never truncated.
fn new_log(port: &str) -> Result<(PathBuf, File), (PathBuf, io::Error)> {
    let dir = logs();
    let stamp = file_stamp();
    for n in 1.. {
        let name = if n == 1 { format!("llama-{stamp}-{port}.log") } else { format!("llama-{stamp}-{port}-{n}.log") };
        let path = dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 100 => continue,
            Err(e) => return Err((path, e)),
        }
    }
    unreachable!()
}

/// The port of `cmd` moved to one that is free and no other server in run/ uses (one still
/// loading may not listen yet); a note when it moved. Call it holding a `StartTurn`.
fn claim_port(cmd: &mut Vec<String>) -> Option<String> {
    let host = flag_value(cmd, "--host").unwrap_or_else(|| "127.0.0.1".into());
    if host.ends_with(".sock") {
        return None;
    }
    let want: u16 = flag_value(cmd, "--port").unwrap_or_else(|| "8080".into()).parse().ok()?;
    let free = pick_port(&host, want, &ports_in_use())?;
    if free == want {
        return None;
    }
    set_flag(cmd, "--port", &free.to_string());
    Some(trf!(
        "port {want} is taken on {host}: using {free} (for this launch only)",
        "porta {want} occupata su {host}: uso la {free} (solo per questo avvio)"
    ))
}

/// Every value given to `flag` becomes `value`; added when there is none.
fn set_flag(cmd: &mut Vec<String>, flag: &str, value: &str) {
    let mut found = false;
    for i in 0..cmd.len() {
        if cmd[i] == flag && i + 1 < cmd.len() {
            cmd[i + 1] = value.to_string();
            found = true;
        } else if cmd[i].strip_prefix(flag).is_some_and(|rest| rest.starts_with('=')) {
            cmd[i] = format!("{flag}={value}");
            found = true;
        }
    }
    if !found {
        cmd.extend([flag.to_string(), value.to_string()]);
    }
}

/// Starting a server is one at a time, also across Corrals: between checking that a port is free
/// and the new server's run file there is a moment when another start would pick the same port.
/// <data>/run/start.lock (the pid and mark of who holds it) can be created by one only; one left
/// by a process that's gone, or held longer than a start ever takes, is stale.
struct StartTurn {
    path: PathBuf,
    held: bool,
    _here: std::sync::MutexGuard<'static, ()>, // the file says which process, not which thread
}

impl StartTurn {
    fn take() -> Self {
        static HERE: Mutex<()> = Mutex::new(());
        let here = lock(&HERE);
        let path = run_dir().join("start.lock");
        let _ = fs::create_dir_all(run_dir());
        let t0 = Instant::now();
        let held = loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    let (pid, mark) = me();
                    let _ = write!(f, "{pid} {mark} {}", unique());
                    break true;
                }
                Err(_) if turn_is_stale(&path) => {
                    let seen = fs::read_to_string(&path).unwrap_or_default();
                    if turn_is_stale(&path) {
                        remove_stale(&path, &seen);
                    }
                }
                // better a start without the turn than no start at all
                Err(_) if t0.elapsed() > Duration::from_secs(10) => break false,
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        };
        Self { path, held, _here: here }
    }
}

impl Drop for StartTurn {
    fn drop(&mut self) {
        if self.held {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn turn_is_stale(path: &Path) -> bool {
    let old =
        fs::metadata(path).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default().as_secs() > 30);
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut words = text.split_whitespace().map(|w| w.parse::<u64>().ok());
    let holder = match (words.next().flatten(), words.next().flatten()) {
        (Some(pid), Some(mark)) => u32::try_from(pid).ok().map(|pid| (pid, mark)),
        _ => None,
    };
    // half written (just created): not stale unless old
    old || holder.is_some_and(|(pid, mark)| !same_process(pid, mark))
}

/// Its process is there, and it is the one that wrote the file. After a reboot, or a crash
/// nobody cleaned up, the pid may belong to another program, which `corral stop` would then
/// kill: the process's mark must match, or (a file without one) it must have started no later
/// than the file says.
pub(crate) fn process_alive(r: &RunFile) -> bool {
    if !pid_alive(r.pid) {
        return false;
    }
    if r.mark != 0
        && let Some(mark) = process_mark(r.pid)
    {
        return mark == r.mark;
    }
    // a minute of slack for clock adjustments; a reused pid comes much later
    process_started(r.pid).is_none_or(|started| started <= r.started + 60)
}

/// The run files in run/ whose server still runs. Clean: the files of servers verifiably gone
/// go, with stale stop requests and temporary files; a file that can't be read stays while its
/// pid lives (another Corral may be writing it).
fn live_runs(clean: bool) -> Vec<RunFile> {
    let mut out = vec![];
    let mut extras = vec![]; // .hold and .charge files: they go with their server
    let older = |p: &Path, secs: u64| {
        fs::metadata(p).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default().as_secs() > secs)
    };
    for e in fs::read_dir(run_dir()).into_iter().flatten().flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_suffix(".json").and_then(|n| n.parse::<u32>().ok()) else {
            let extra = name.strip_suffix(".hold").or_else(|| name.strip_suffix(".charge"));
            if let Some(pid) = extra.and_then(|n| n.parse::<u32>().ok()) {
                extras.push((pid, path));
                continue;
            }
            let stale = (name.ends_with(".stop") && older(&path, 600))
                || ((name.contains(".tmp-") || name.contains(".stale-")) && older(&path, 60));
            if clean && stale {
                let _ = fs::remove_file(&path);
            }
            continue;
        };
        match read_run(&path) {
            Some(r) if process_alive(&r) => out.push(r),
            Some(r) if clean => remove_run(r.pid, r.mark),
            None if clean && !pid_alive(pid) => {
                let _ = fs::remove_file(&path);
            }
            _ => {}
        }
    }
    if clean {
        for (pid, path) in extras {
            if !out.iter().any(|r| r.pid == pid) && !pid_alive(pid) && older(&path, 60) {
                let _ = fs::remove_file(path);
            }
        }
    }
    out.sort_by_key(|r| r.started);
    out
}

/// Servers left running (by a previous Corral, the CLI, a service); stale files go.
pub fn adopt() -> Vec<Server> {
    adopt_new(&[])
}

/// The servers in run/ that aren't among `known` yet (started by the CLI or a service after
/// this Corral opened): call it now and then, the servers already there aren't doubled. Stale
/// files go. Never one this process started and doesn't keep: a `Server` of this process holds
/// it already (a benchmark's, a screen's not in `known`), and stops it when it goes.
pub fn adopt_new(known: &[Server]) -> Vec<Server> {
    let me = me();
    let fresh = live_runs(true)
        .into_iter()
        .filter(|r| !known.iter().any(|s| s.is(r)))
        .filter(|r| r.keep || owner_of(r, me, true) != Owner::Me);
    fresh.map(Server::adopted).collect()
}

/// The servers running now, for `corral status` and `corral stop`. Read only: a server still
/// binding its port counts, and no file is removed (a running Corral may own them).
pub fn running_now() -> Vec<RunFile> {
    live_runs(false)
}

/// Stop server `pid` (mark `mark`), not a child of this process: graceful first, a kill of it and
/// its processes after `grace`. True once it is verifiably gone (or was never that process).
pub(crate) fn stop_not_ours(pid: u32, mark: u64, grace: Duration) -> bool {
    let gone_within = |d: Duration| {
        let t0 = Instant::now();
        while same_process(pid, mark) && t0.elapsed() < d {
            thread::sleep(Duration::from_millis(50));
        }
        !same_process(pid, mark)
    };
    if !same_process(pid, mark) {
        return true;
    }
    signal_stop(pid, false); // Windows: the kill already
    if gone_within(grace) {
        return true;
    }
    if same_process(pid, mark) {
        kill_group(pid);
    }
    gone_within(Duration::from_secs(2))
}

/// Ask the process `pid` to stop: SIGINT, the graceful Ctrl+C (`force`: SIGKILL to it and the
/// processes it started, see `kill_group`). Windows: always a kill of the tree, console events
/// can't target one process. Check first that `pid` is still the server you mean.
pub fn signal_stop(pid: u32, force: bool) {
    #[cfg(unix)]
    if !force {
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) };
        return;
    }
    let _ = force;
    kill_group(pid);
}

/// Stop a server that may not be our child and wait for it: graceful first, a kill after `grace`.
/// The CLI uses `stop_pid_checked`; only the tests keep this one.
#[cfg(test)]
pub fn stop_pid(pid: u32, grace: Duration) {
    stop_pid_checked(pid, grace);
}

/// `stop_pid`, true once the server has ended. Only the process its run file names is signalled
/// (the pid checked against its mark); its owner is told the stop was asked for, so it doesn't
/// restart it as after a crash. The run file goes only once the process is verifiably gone.
pub fn stop_pid_checked(pid: u32, grace: Duration) -> bool {
    let Some(run) = read_run(&run_path(pid)) else { return !pid_alive(pid) };
    if !process_alive(&run) {
        remove_run(pid, run.mark);
        return true;
    }
    ask_stop(pid, run.mark);
    let wait = |d: Duration| {
        let t0 = Instant::now();
        while process_alive(&run) && t0.elapsed() < d {
            thread::sleep(Duration::from_millis(100));
        }
        !process_alive(&run)
    };
    signal_stop(pid, false);
    // Windows: that was the kill already
    let ended = wait(if cfg!(unix) { grace } else { Duration::from_secs(5) }) || {
        signal_stop(pid, true);
        wait(Duration::from_secs(5))
    };
    if ended {
        remove_run(pid, run.mark);
    }
    ended
}

// -- the end of a log -------------------------------------------------------------------------------

/// The last `max` bytes of a file as text, from the first whole line.
pub fn read_tail(path: &Path, max: u64) -> String {
    let Ok(mut f) = File::open(path) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max);
    let mut buf = vec![];
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    if start == 0 {
        return text;
    }
    // the read began halfway through a line: drop that piece
    text.split_once('\n').map(|(_, rest)| rest.to_string()).unwrap_or_default()
}

/// A log line that reports a problem: llama.cpp's "E" level, or the words of an abort.
fn says_error(line: &str) -> bool {
    let level_e = line.split_whitespace().nth(1) == Some("E"); // "0.01.234.567 E srv  …"
    let lower = line.to_lowercase();
    level_e || lower.contains("error") || lower.contains("failed") || lower.contains("assert")
}

/// The lines llama-server prints after the one that says why the model did not load.
fn only_repeats_failure(line: &str) -> bool {
    line.contains("exiting due to") || line.contains("failed to load model")
}

/// Why a server ended, from its log: the last of its last lines that reports a problem,
/// passing over the ones that only repeat that the load failed. "" when none does (a
/// segfault writes nothing): any other line would look like the cause.
pub fn last_error(log: &Path) -> String {
    let tail = read_tail(log, 16 << 10);
    let lines: Vec<&str> = tail.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let recent = &lines[lines.len().saturating_sub(20)..];
    let errors: Vec<&str> = recent.iter().rev().copied().filter(|l| says_error(l)).collect();
    let Some(cause) = errors.iter().find(|l| !only_repeats_failure(l)).or(errors.first()) else {
        return String::new();
    };
    if cause.contains("unknown model architecture") {
        return trf!(
            "{} · llama.cpp too old for this model: update it",
            "{} · llama.cpp troppo vecchio per questo modello: aggiornalo",
            clip(cause, 120)
        );
    }
    clip(cause, 160)
}

// -- helpers for the dashboard ------------------------------------------------------------------------

/// Only web pages may be opened: links come from feeds and APIs, and another scheme (file:,
/// a custom handler) could start whatever program is registered for it.
pub fn browsable(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Open `url` in the default browser, without waiting for it.
pub fn open_url(url: &str) -> io::Result<()> {
    if !browsable(url) {
        return Err(io::Error::other(tr!("not an http(s) address", "non è un indirizzo http(s)")));
    }
    if cfg!(test) {
        return Ok(()); // no browser opening during the tests
    }
    let mut c = if cfg!(windows) {
        // not `cmd /C start`: cmd would run whatever follows a & or | in the URL
        let mut c = Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else {
        let mut c = Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" });
        c.arg(url);
        c
    };
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    thread::spawn(move || child.wait()); // reap it
    Ok(())
}

/// The address of a server on this machine in `url` ("http://127.0.0.1:8080/…" -> host, port).
pub fn local_address(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    let (host, port) = authority.rsplit_once(':')?;
    let local = matches!(host, "localhost" | "0.0.0.0" | "[::1]" | "[::]") || host.starts_with("127.");
    local.then_some((host, port))
}

/// The ssh command, run on the user's computer, that makes `host:port` of this machine reachable
/// there as localhost:port. `ssh_connection` is $SSH_CONNECTION ("client_ip client_port
/// server_ip server_port"), `user` the user name here.
pub fn tunnel_command(host: &str, port: &str, ssh_connection: &str, user: &str) -> String {
    let fields: Vec<&str> = ssh_connection.split_whitespace().collect();
    let server = fields.get(2).copied().unwrap_or("<server>");
    let ssh_port = fields.get(3).copied().unwrap_or("22");
    let target = match host {
        "localhost" | "0.0.0.0" => "127.0.0.1",
        "::" | "[::]" | "::1" => "[::1]",
        h => h,
    };
    let port_flag = if ssh_port == "22" { String::new() } else { format!("-p {ssh_port} ") };
    let login = if user.is_empty() { server.to_string() } else { format!("{user}@{server}") };
    format!("ssh {port_flag}-L {port}:{target}:{port} {login}")
}

/// Hand `text` to the system clipboard tool; false = none available.
pub fn clipboard(text: &str) -> bool {
    if cfg!(test) {
        return !text.is_empty(); // the tests leave the real clipboard alone
    }
    let tools: &[&[&str]] = if cfg!(windows) {
        &[&["clip"]]
    } else if cfg!(target_os = "macos") {
        &[&["pbcopy"]]
    } else {
        &[&["wl-copy"], &["xclip", "-selection", "clipboard"], &["xsel", "-ib"]]
    };
    tools.iter().any(|t| {
        let Ok(mut c) =
            Command::new(t[0]).args(&t[1..]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        else {
            return false;
        };
        let wrote = c.stdin.take().is_some_and(|mut i| i.write_all(text.as_bytes()).is_ok());
        c.wait().is_ok_and(|s| s.success()) && wrote
    })
}

/// Standard base64 with '=' padding (the terminal's OSC 52 clipboard wants it).
pub fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        // 3 bytes = 24 bits = 4 letters of 6 bits; a short last chunk ends with '='
        let byte = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let bits = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        for i in 0..4 {
            let letter = ALPHABET[((bits >> (18 - 6 * i)) & 63) as usize] as char;
            out.push(if i <= chunk.len() { letter } else { '=' });
        }
    }
    out
}

/// Streamed answer to the dashboard's test prompt.
pub enum Chunk {
    Text(String),
    /// generated tokens, tokens/s (from the server's timings, else measured)
    Done(u64, f64),
    Err(String),
}

/// The dashboard's test prompt (at most 1024 tokens), streamed as the arena streams its answers
/// (`arena::stream`); blocking (run it in a Task). Returns when the answer ends or the receiver
/// is dropped (the connection closes and the server stops).
pub fn chat(base: &str, key: &str, model: &str, prompt: &str, tx: &Sender<Chunk>) {
    use crate::arena::{self, Msg};
    let target = arena::Target { base: base.into(), key: key.into(), model: model.into(), ..Default::default() };
    let opts = arena::Options { max_tokens: 1024, ..Default::default() };
    arena::stream(&target, &opts, prompt, &mut |m| match m {
        Msg::Thinking(s) | Msg::Text(s) => tx.send(Chunk::Text(s)).is_ok(),
        Msg::First(_) => true,
        Msg::End(end) => {
            let _ = tx.send(Chunk::Done(end.tokens, end.tps));
            false
        }
        Msg::Err(e) => {
            let _ = tx.send(Chunk::Err(e));
            false
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    /// A pid that was a process a moment ago and is no more.
    fn dead_pid() -> u32 {
        let mut quick = Command::new(if cfg!(windows) { "cmd" } else { "true" });
        if cfg!(windows) {
            quick.args(["/C", "exit"]);
        }
        let mut child = quick.stdout(Stdio::null()).spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[test]
    fn endpoints_are_urls_a_client_here_can_use() {
        assert_eq!(endpoint("0.0.0.0", "8080"), "127.0.0.1:8080"); // not localhost: ::1 first on Windows
        assert_eq!(endpoint("", "8080"), "127.0.0.1:8080");
        assert_eq!(endpoint("::", "8080"), "[::1]:8080");
        assert_eq!(endpoint("[::]", "8080"), "[::1]:8080");
        assert_eq!(endpoint("::1", "9000"), "[::1]:9000");
        assert_eq!(endpoint("fe80::2", "1"), "[fe80::2]:1");
        assert_eq!(endpoint("[::1]", "9000"), "[::1]:9000");
        assert_eq!(endpoint("192.168.1.5", "80"), "192.168.1.5:80");
        assert_eq!(endpoint("localhost", "80"), "localhost:80");
        assert_eq!(local_address("http://[::1]:9000/v1"), Some(("[::1]", "9000")));
        assert_eq!(tunnel_command("::", "9000", "a 1 10.0.0.1 22", ""), "ssh -L 9000:[::1]:9000 10.0.0.1");
    }

    #[test]
    fn address_and_key_come_from_the_final_command_line() {
        // the preset's port, then another among the extra arguments: the last one wins
        let cmd = words("srv -m x.gguf --host 0.0.0.0 --port 8080 --api-key k1,k2 --port=9001");
        assert_eq!(address(&cmd), ("http://127.0.0.1:9001".into(), "k1".into()));
        assert_eq!(address(&words("srv -m x.gguf")), ("http://127.0.0.1:8080".into(), String::new()));
        assert_eq!(address(&words("srv --host :: --api-key ,k2")).0, "http://[::1]:8080");
        assert_eq!(address(&words("srv --api-key ,k2")).1, "k2");
        let file = BASE.join(format!("keys-{}.txt", std::process::id()));
        fs::write(&file, "\n  first-key \nsecond\n").unwrap();
        let cmd = words(&format!("srv --api-key-file {}", file.display()));
        assert_eq!(address(&cmd).1, "first-key");
        let _ = fs::remove_file(&file);
        let mut cmd = words("srv --port 1 --port=2");
        set_flag(&mut cmd, "--port", "3");
        assert_eq!(cmd, words("srv --port 3 --port=3"));
        let mut cmd = words("srv");
        set_flag(&mut cmd, "--port", "3");
        assert_eq!(flag_value(&cmd, "--port").as_deref(), Some("3"));
    }

    #[test]
    fn a_port_of_another_run_file_is_skipped() {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe); // free now, but a server in run/ has it (still loading: not listening yet)
        let picked = pick_port("127.0.0.1", port, &[port]).unwrap();
        assert!(picked > port);
        assert_eq!(pick_port("127.0.0.1", port, &[]), Some(port));
        assert_eq!(pick_port("not a host", port, &[]), None);
    }

    #[test]
    fn owners_decide_who_stops_a_server_on_quit() {
        let me = (100, 7);
        let run = |owner: u32, owner_mark: u64, keep: bool| RunFile { owner, owner_mark, keep, ..RunFile::default() };
        assert_eq!(owner_of(&run(100, 7, false), me, true), Owner::Me);
        assert_eq!(owner_of(&run(100, 7, true), me, true), Owner::Me); // kept: still mine, not stopped
        assert_eq!(owner_of(&run(100, 8, false), me, false), Owner::TakeOver, "an older process with my pid");
        assert_eq!(owner_of(&run(200, 1, false), me, true), Owner::Other, "another Corral, running");
        assert_eq!(owner_of(&run(200, 1, false), me, false), Owner::TakeOver, "left behind");
        assert_eq!(owner_of(&run(200, 1, true), me, false), Owner::Other, "kept: nobody stops it");
        assert_eq!(owner_of(&run(0, 0, false), me, false), Owner::Other, "a run file from before owners");
        assert_eq!(owner_of(&run(100, 0, false), (100, 0), true), Owner::Me, "no marks: the pid decides");
    }

    #[test]
    fn a_stop_asked_for_is_not_a_crash() {
        assert!(crashed(Some(1), true, 0, false));
        assert!(crashed(Some(-9), true, 0, false));
        assert!(!crashed(Some(1), true, 0, true), "`corral stop` or another Corral stopped it");
        assert!(!crashed(Some(1), true, 1, false), "stopped here");
        assert!(!crashed(Some(1), false, 0, false), "never came up");
        assert!(!crashed(Some(0), true, 0, false));
        assert!(!crashed(None, true, 0, false));
        let pid = 4_000_000_001;
        assert!(!stop_asked(pid, 5));
        ask_stop(pid, 5);
        assert!(stop_asked(pid, 5));
        assert!(!stop_asked(pid, 6), "asked of an older process with this pid");
        forget_run(pid, 5);
        assert!(!stop_asked(pid, 5));
    }

    #[test]
    fn run_files_are_written_whole_and_old_ones_still_read() {
        let pid = 4_000_000_002;
        let path = run_path(pid);
        let run = RunFile {
            pid,
            base: "http://127.0.0.1:1".into(),
            api_key: "sk".into(),
            started: 5,
            owner: 9,
            owner_mark: 10,
            mark: 11,
            ..RunFile::default()
        };
        write_run(&path, &run).unwrap();
        write_run(&path, &run).unwrap(); // over an existing one
        let back = read_run(&path).unwrap();
        assert_eq!((back.pid, back.owner, back.owner_mark, back.mark, back.api_key.as_str()), (pid, 9, 10, 11, "sk"));
        let tmp = |e: &fs::DirEntry| e.file_name().to_string_lossy().contains(&format!("{pid}.json.tmp"));
        assert!(!fs::read_dir(run_dir()).unwrap().flatten().any(|e| tmp(&e)), "no temporary file left");
        remove_run(pid, 12);
        assert!(path.exists(), "another process's file by now: it stays");
        remove_run(pid, 11);
        assert!(!path.exists());
        // written before owners and marks: nobody's
        let old = r#"{"pid":1,"base":"http://localhost:8080","api_key":"","log":"x.log","started":1,"keep":false,
            "info":{"alias":"a","model":"m","mmproj":"","endpoint":"localhost:8080","install":"i","backend":"b",
            "version":"v","settings":[]}}"#;
        let old: RunFile = serde_json::from_str(old).unwrap();
        assert_eq!((old.owner, old.owner_mark, old.mark), (0, 0, 0));
    }

    #[test]
    fn a_run_file_is_its_process_or_nothing() {
        let me = std::process::id();
        let mark = my_mark();
        let mut run = RunFile { pid: me, started: unix_now(), mark, ..RunFile::default() };
        assert!(process_alive(&run));
        if mark != 0 {
            run.mark = mark + 1;
            assert!(!process_alive(&run), "same pid, another process");
        }
        run.pid = dead_pid();
        run.mark = 0;
        assert!(!process_alive(&run));
        assert!(!pid_alive(0));
    }

    /// A router's API on a local port: GET /models answers `models` (changeable), its events are
    /// not there (404), loads and unloads are noted in `posts`.
    fn fake_router(models: Arc<Mutex<String>>, posts: Arc<Mutex<Vec<String>>>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        thread::spawn(move || {
            for s in l.incoming().flatten() {
                let (models, posts) = (models.clone(), posts.clone());
                thread::spawn(move || {
                    let mut r = BufReader::new(&s);
                    let (mut first, mut line, mut length) = (String::new(), String::new(), 0usize);
                    let _ = r.read_line(&mut first);
                    while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                        line.clear();
                    }
                    let mut body = vec![0; length];
                    let _ = r.read_exact(&mut body);
                    let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let (code, text) = match path.split('?').next().unwrap_or("") {
                        "/health" => (200, "{}".to_string()),
                        "/models" => (200, lock(&models).clone()),
                        "/metrics" => (200, "llamacpp:tokens_predicted_total 1\n".to_string()),
                        "/models/load" | "/models/unload" => {
                            lock(&posts).push(format!("{path} {}", String::from_utf8_lossy(&body)));
                            (200, r#"{"success":true}"#.to_string())
                        }
                        _ => (404, "{}".to_string()),
                    };
                    let head =
                        format!("HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", text.len());
                    let _ = (&s).write_all(head.as_bytes());
                    let _ = (&s).write_all(text.as_bytes());
                });
            }
        });
        base
    }

    #[test]
    fn a_router_watched_by_its_owner_applies_rules_and_tells_alerts() {
        let me = std::process::id();
        let models = Arc::new(Mutex::new(
            r#"{"data":[{"id":"a","status":{"value":"loaded","args":["s","--port","1"]}},{"id":"b","status":{"value":"unloaded"}}]}"#
                .to_string(),
        ));
        let posts = Arc::new(Mutex::new(vec![]));
        let base = fake_router(models.clone(), posts.clone());
        // its log already says it ran out of memory once: history, not news
        let log = BASE.join(format!("router-{me}.log"));
        fs::write(&log, "0.01 E srv  cudaMalloc failed: out of memory\n").unwrap();
        let alias = format!("fleet-{me}");
        let run = RunFile {
            pid: me,
            base,
            log: log.clone(),
            started: unix_now(),
            keep: true, // this test process plays the router: never stopped
            info: Info { alias: alias.clone(), router: true, ..Info::default() },
            owner: me,
            owner_mark: my_mark(),
            mark: my_mark(),
            ..RunFile::default()
        };
        let mut s = Server::new(run, None, vec![], true);
        assert!(s.in_charge());
        s.set_rules(BTreeMap::from([("b".to_string(), crate::router::Rule { pin: true, ttl_min: None })]));
        s.watch_model(Some("a".into()));
        let mine = |s: &mut Server| {
            s.pump();
            alerts::since(0).into_iter().filter(|a| a.server == alias).map(|a| a.kind).collect::<Vec<_>>()
        };
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(10) && lock(&posts).is_empty() {
            mine(&mut s);
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(lock(&posts)[..], ["/models/load {\"model\":\"b\"}"], "the pinned model loaded again");
        let seen = mine(&mut s);
        assert!(seen.contains(&Kind::PinReloaded), "{seen:?}");
        assert!(!seen.iter().any(|k| matches!(k, Kind::OutOfMemory { .. })), "{seen:?}");
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(5) && s.dash.m.source != Source::Polling {
            mine(&mut s);
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(s.dash.m.source, Source::Polling, "no events in this build: GET /models every second");
        assert_eq!(s.dash.m.models.len(), 2);
        // a line written now is news; an unload asked here is not an eviction
        fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(b"0.02 E srv  ErrorOutOfDeviceMemory\n")
            .unwrap();
        s.control().unload("a").unwrap();
        *lock(&models) =
            r#"{"data":[{"id":"a","status":{"value":"unloaded"}},{"id":"b","status":{"value":"loading"}}]}"#.into();
        let t0 = Instant::now();
        let mut seen = vec![];
        while t0.elapsed() < Duration::from_secs(10) && !seen.iter().any(|k| matches!(k, Kind::OutOfMemory { .. })) {
            seen = mine(&mut s);
            thread::sleep(Duration::from_millis(100));
        }
        assert!(seen.iter().any(|k| matches!(k, Kind::OutOfMemory { .. })), "{seen:?}");
        thread::sleep(Duration::from_millis(1500));
        let seen = mine(&mut s);
        assert!(!seen.iter().any(|k| matches!(k, Kind::Evicted { .. })), "{seen:?}");
        assert!(
            alerts::read(&alerts::events_path(), KEEP_READ).iter().any(|a| a.server == alias),
            "recorded: in charge"
        );
        drop(s);
        let _ = fs::remove_file(&log);
    }

    const KEEP_READ: usize = 1000;

    fn pump_until(s: &mut Server, done: impl Fn(&Server) -> bool) {
        let t0 = Instant::now();
        while !done(s) && t0.elapsed() < Duration::from_secs(15) {
            s.pump();
            thread::sleep(Duration::from_millis(50));
        }
        assert!(done(s), "{}", read_tail(s.log_path(), 2048));
    }

    /// Every start of a model records the preset its values are (the interface's starts too:
    /// from state.json as saved); a restart the user asks for runs the exact launch again, an
    /// adopted server's from its run file, with its key back on it.
    #[test]
    fn a_restart_now_reuses_the_exact_launch() {
        let _disk = crate::fake::disk();
        let _servers = crate::fake::shared_servers();
        let m = crate::cli::tests::on_the_fake_llama_cpp::model("Again-Q4_K_M.gguf");
        let mut p = crate::preset::defaults(&m);
        p.insert("port".into(), crate::tui::tests::free_port());
        p.insert("alias".into(), "Again".into());
        p.insert("api_key".into(), "sk-di-nuovo".into());
        let mut state = State::default();
        crate::preset::put_named(&mut state, &m, "uno", &p);
        crate::preset::put_named(&mut state, &m, "due", &p);
        crate::preset::select_preset(&mut state, &m, "due");
        assert_eq!(preset_named(&state, &m, &p), "due", "the selected one first");
        let mut draft = p.clone();
        draft.insert("ctx".into(), "1234".into());
        assert_eq!(preset_named(&state, &m, &draft), "", "values no preset has");
        save_state(&state).unwrap();
        let inst = crate::fake::install();
        assert_eq!(model_launch(&inst, "b9999", &m, &draft).info.preset(), "");
        let launch = model_launch(&inst, "b9999", &m, &p);
        assert_eq!(launch.info.preset(), "due");
        let mut s = Server::start(&launch, vec![]).unwrap();
        pump_until(&mut s, |s| s.dash.m.health == "ok");
        assert!(s.restart_now().is_err(), "still running");
        assert!(!s.stop_was_asked());
        s.stop();
        pump_until(&mut s, |s| !s.running());
        assert!(s.stop_was_asked());
        let mut fresh = s.restart_now().unwrap();
        assert_eq!((fresh.id, fresh.preset()), (s.id, "due"));
        assert_eq!(fresh.launch().map(|l| l.cmd), Some(launch.cmd.clone()));
        pump_until(&mut fresh, |s| s.dash.m.health == "ok");
        // adopted: no launch, its run file's command line (the key went to the environment)
        fresh.launch = None;
        assert!(!fresh.run.cmd.iter().any(|a| a == "sk-di-nuovo"));
        let again = fresh.launch().unwrap();
        assert!(again.cmd.windows(2).any(|w| w == ["--api-key", "sk-di-nuovo"]), "{:?}", again.cmd);
        assert!(again.cmd.iter().any(|a| a == "--metrics") && again.info.preset() == "due");
        fresh.stop();
        pump_until(&mut fresh, |s| !s.running());
    }

    #[test]
    fn adoption_cleans_what_is_verifiably_gone() {
        let _alone = crate::fake::all_servers(); // it adopts every server in run/
        let dead = dead_pid();
        let me = std::process::id();
        fs::create_dir_all(run_dir()).unwrap();
        // half written, by a process still alive: it stays; by one that's gone: it goes
        fs::write(run_path(me), "{\"pid\":").unwrap();
        fs::write(run_path(dead), "{\"pid\":").unwrap();
        live_runs(true);
        assert!(run_path(me).exists() && !run_path(dead).exists());
        // this process as a kept server (kept: dropping it must not stop the test)
        let log = BASE.join(format!("adopt-{me}.log"));
        let run = RunFile {
            pid: me,
            base: "http://127.0.0.1:1".into(),
            log: log.clone(),
            started: unix_now(),
            keep: true,
            mark: my_mark(),
            owner: me,
            owner_mark: my_mark(),
            ..RunFile::default()
        };
        write_run(&run_path(me), &run).unwrap();
        let found: Vec<Server> = adopt().into_iter().filter(|s| s.pid == me).collect();
        assert_eq!(found.len(), 1);
        assert!(found[0].owned && !found[0].stops_on_quit(), "mine, but kept");
        assert!(adopt_new(&found).iter().all(|s| s.pid != me), "not adopted twice");
        drop(found);
        assert!(run_path(me).exists(), "kept: its run file stays");
        let _ = fs::remove_file(run_path(me));
        // a server this process started and doesn't keep is held by one of its `Server`s already
        let mut child = Command::new(if cfg!(windows) { "ping" } else { "sleep" })
            .args(if cfg!(windows) { &["-n", "30", "127.0.0.1"][..] } else { &["30"] })
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let mut run = RunFile { pid, mark: process_mark(pid).unwrap_or(0), keep: false, ..run };
        write_run(&run_path(pid), &run).unwrap();
        assert!(adopt_new(&[]).iter().all(|s| s.pid != pid), "not adopted: not kept, and mine");
        run.keep = true;
        write_run(&run_path(pid), &run).unwrap();
        let kept: Vec<Server> = adopt_new(&[]).into_iter().filter(|s| s.pid == pid).collect();
        assert_eq!(kept.len(), 1, "kept: a next Corral (here, this one) takes it");
        drop(kept); // kept: not stopped
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_file(run_path(pid));
    }

    #[test]
    fn a_long_log_replays_its_start_and_its_end() {
        let path = BASE.join(format!("long-{}.log", std::process::id()));
        let mut text = String::from("# 2026-12-18 10:00:00  llama-server -m x.gguf\n");
        text += "0.00.1 I srv    load_model: initializing, n_slots = 2, n_ctx_slot = 4096\n";
        let filler = format!("0.01.0 I srv    {}\n", "x".repeat(100));
        while text.len() < (LOG_HEAD + LOG_TAIL) as usize * 2 {
            text += &filler;
        }
        text += "0.09.9 I srv    the last line\n";
        fs::write(&path, &text).unwrap();
        let (tx, rx) = mpsc::channel();
        let on = Arc::new(AtomicBool::new(true));
        let off = on.clone();
        let t = thread::spawn(move || tail(path.clone(), on, tx));
        let mut lines = vec![];
        while let Ok(l) = rx.recv_timeout(Duration::from_millis(500)) {
            lines.push(l);
        }
        off.store(false, Ordering::Relaxed);
        t.join().unwrap();
        assert!(lines[0].contains("n_slots = 2"), "the start, without the header: {}", lines[0]);
        assert!(lines.iter().any(|l| l.contains("KiB di log saltati")));
        assert_eq!(lines.last().map(String::as_str), Some("0.09.9 I srv    the last line"));
        let expected = (LOG_HEAD + LOG_TAIL) as usize / filler.len() + 10;
        assert!(lines.len() < expected, "{} lines", lines.len());
        assert!(lines.iter().all(|l| l.starts_with("0.") || l.contains("saltati")), "only whole lines");
    }

    /// A kept server adopted after its log recorded requests: those are in the history already
    /// (whoever was in charge wrote them), not activity of the adoption's minute; what comes after is.
    #[test]
    fn an_adoption_does_not_record_the_old_log_again() {
        let me = std::process::id();
        let log = BASE.join(format!("hist-{me}.log"));
        let line = |i: usize| {
            format!(
                "0.05.{i:03} I slot print_timing: id  0 | task {i} | prompt eval time =      20.00 ms /    25 tokens \
                 (    0.80 ms per token,  1250.00 tokens per second)\n"
            )
        };
        let text: String = std::iter::once("# 2026-12-17 10:00:00  llama-server -m x.gguf\n".to_string())
            .chain((0..50).map(line))
            .collect();
        fs::write(&log, text).unwrap();
        let alias = format!("hist-{me}");
        let run = RunFile {
            pid: me,
            base: "http://127.0.0.1:1".into(),
            log: log.clone(),
            started: unix_now() - 86_400,
            keep: true, // this test process plays the server: never stopped
            info: Info { alias: alias.clone(), ..Info::default() },
            owner: me,
            owner_mark: my_mark(),
            mark: my_mark(),
            ..RunFile::default()
        };
        let mut s = Server::adopted(run);
        assert!(s.in_charge());
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(10) && (s.dash.replaying || s.recorded.is_none()) {
            s.pump();
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(s.dash.own_log().totals.requests, 50, "the old log read back");
        // three new requests after the adoption: those count
        let mut f = OpenOptions::new().append(true).open(&log).unwrap();
        f.write_all((50..53).map(line).collect::<String>().as_bytes()).unwrap();
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(10) && s.dash.own_log().totals.requests < 53 {
            s.pump();
            thread::sleep(Duration::from_millis(50));
        }
        drop(s); // writes the minute so far
        let total: u64 = history::summary(&history::dir(), unix_now() + 120, history::Span::Day)
            .iter()
            .filter(|x| x.server == alias)
            .map(|x| x.requests)
            .sum();
        let _ = fs::remove_file(&log);
        assert_eq!(total, 3, "only the requests after the adoption");
    }

    /// A process of this test's own that stands for another Corral (its pid and mark).
    fn another_corral() -> Child {
        let mut c = Command::new(if cfg!(windows) { "ping" } else { "sleep" });
        c.args(if cfg!(windows) { &["-n", "30", "127.0.0.1"][..] } else { &["30"] });
        c.stdout(Stdio::null()).spawn().unwrap()
    }

    /// Only one Corral is in charge of a server whose owner is gone: the one holding its charge
    /// file; another takes it over once that one is gone too.
    #[test]
    fn one_corral_in_charge_of_a_server_left_behind() {
        let mut server = another_corral(); // the server (the other tests use this process's pid)
        let me = server.id();
        let log = BASE.join(format!("charge-{me}.log"));
        fs::write(&log, "").unwrap();
        let run = RunFile {
            pid: me,
            base: "http://127.0.0.1:1".into(),
            log: log.clone(),
            started: unix_now(),
            keep: true,
            owner: dead_pid(), // its owner was a `corral start` that ended
            owner_mark: 1,
            mark: process_mark(me).unwrap_or(0),
            ..RunFile::default()
        };
        let mut other = another_corral();
        let holder = format!("{} {}", other.id(), process_mark(other.id()).unwrap_or(0));
        fs::create_dir_all(run_dir()).unwrap();
        fs::write(charge_path(me), &holder).unwrap();
        let mut s = Server::adopted(run);
        assert!(!s.owned);
        assert!(!s.in_charge(), "another Corral that runs is in charge");
        assert_eq!(fs::read_to_string(charge_path(me)).unwrap(), holder, "its charge stays");
        let _ = other.kill();
        let _ = other.wait();
        thread::sleep(Duration::from_millis(200));
        s.in_charge = None; // the next look (every 30 s)
        assert!(s.in_charge(), "that one is gone: this Corral takes over");
        assert_eq!(fs::read_to_string(charge_path(me)).unwrap(), charge_text());
        drop(s); // kept: still running, the charge goes for the next Corral
        assert!(!charge_path(me).exists());
        let _ = server.kill();
        let _ = server.wait();
        let _ = fs::remove_file(&log);
    }

    /// A Corral that runs with SIGINT ignored (inherited, as from `corral … &` in a script) still
    /// starts servers that a graceful stop ends.
    #[cfg(unix)]
    #[test]
    fn a_server_hears_sigint_even_if_corral_ignores_it() {
        use std::os::unix::process::CommandExt;
        let mut c = Command::new("sh");
        c.args(["-c", "exec sleep 30"]);
        // what the child would inherit from a Corral that ignores SIGINT; runs before detach's
        unsafe {
            c.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_IGN);
                Ok(())
            });
        }
        detach(&mut c);
        let mut child = c.stdout(Stdio::null()).spawn().unwrap();
        thread::sleep(Duration::from_millis(200));
        signal_stop(child.id(), false);
        let t0 = Instant::now();
        while matches!(child.try_wait(), Ok(None)) && t0.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(20));
        }
        let ended = !matches!(child.try_wait(), Ok(None));
        let _ = child.kill();
        let _ = child.wait();
        assert!(ended, "SIGINT stops it");
    }

    /// The quit stop of a server that isn't this process's child: its run file goes only once it
    /// is verifiably gone; one that ignores the graceful stop is killed after the grace.
    #[test]
    fn a_server_not_ours_is_forgotten_only_once_gone() {
        let mut c = if cfg!(windows) {
            let mut c = Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "trap '' INT; sleep 30 & wait"]);
            c
        };
        detach(&mut c);
        let mut child = c.stdout(Stdio::null()).spawn().unwrap();
        let (pid, mark) = (child.id(), process_mark(child.id()).unwrap_or(0));
        thread::sleep(Duration::from_millis(300));
        let t0 = Instant::now();
        assert!(stop_not_ours(pid, mark, Duration::from_millis(500)), "killed after the grace");
        assert!(t0.elapsed() < Duration::from_secs(5));
        let _ = child.wait();
        assert!(!same_process(pid, mark));
        assert!(stop_not_ours(pid, mark, Duration::from_millis(100)), "gone already");
    }

    /// A router's model unloaded on purpose (`corral unload`, `ModelControl::unload`) is written
    /// where the Corral in charge, maybe another process, reads it; loading it again ends it.
    #[test]
    fn holds_of_a_router_s_models() {
        let pid = 4_000_000_003;
        set_hold(pid, "a", true);
        set_hold(pid, "b", true);
        assert_eq!(holds(pid).keys().collect::<Vec<_>>(), ["a", "b"]);
        assert!(holds(pid)["a"] >= unix_now() - 5);
        set_hold(pid, "a", false);
        assert_eq!(holds(pid).keys().collect::<Vec<_>>(), ["b"]);
        forget_run(pid, 0); // the router ended
        assert!(holds(pid).is_empty() && !hold_path(pid).exists());
        assert!(holds(4_000_000_004).is_empty(), "none written");
        // stopped by another process (`corral stop`): the run file goes, and the holds with it
        set_hold(pid, "a", true);
        remove_run(pid, 0);
        assert!(!hold_path(pid).exists());
    }

    /// A server started by `corral start --foreground` says so in its run file (for `corral
    /// restart`, which leaves a service's server to its service); older run files don't.
    #[test]
    fn a_foreground_owner_is_in_the_run_file() {
        let run = RunFile { pid: 4_000_000_005, foreground: true, ..RunFile::default() };
        let text = serde_json::to_string(&run).unwrap();
        let back: RunFile = serde_json::from_str(&text).unwrap();
        assert!(back.foreground);
        let plain = serde_json::to_string(&RunFile::default()).unwrap();
        assert!(!plain.contains("foreground"), "not written when false: {plain}");
    }

    /// Windows: Corral's own standard handles are not inherited by a detached server (it would
    /// hold the pipe of `corral start | …` or of the ssh that ran it open until it ends).
    #[cfg(windows)]
    #[test]
    fn a_detached_server_doesnt_inherit_corral_s_output() {
        let h = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        if h.is_null() || h as isize == -1 || unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 1) } == 0 {
            return; // no standard error to look at here
        }
        let flags = |h| {
            let mut f = 0u32;
            unsafe { GetHandleInformation(h, &mut f) };
            f
        };
        assert_eq!(flags(h) & HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
        let mut c = Command::new("cmd");
        detach(&mut c);
        assert_eq!(flags(h) & HANDLE_FLAG_INHERIT, 0, "no longer inherited");
    }

    #[test]
    fn metrics_parsing() {
        let prom =
            parse_prom("# HELP x\nllamacpp:tokens_predicted_total 400\nllamacpp:requests_deferred 2\nbad line\n");
        assert_eq!(prom.get("tokens_predicted_total"), Some(&400.0));
        assert_eq!(prom.get("requests_deferred"), Some(&2.0));
        assert_eq!(prom.len(), 2);
        // b12283: busy slot without n_past; older builds report n_past
        let v: Value = serde_json::from_str(
            r#"[{"id":0,"n_ctx":4096,"is_processing":true,"n_prompt_tokens":155,"next_token":[{"n_decoded":139}]},
                {"id":1,"n_ctx":4096,"is_processing":false},
                {"id":2,"n_ctx":4096,"is_processing":false,"n_past":77}]"#,
        )
        .unwrap();
        let s = parse_slots(&v);
        assert_eq!(s[0], Slot { id: 0, n_ctx: 4096, used: 294, decoded: 139, busy: true });
        assert_eq!((s[1].used, s[1].busy, s[2].used), (0, false, 77));
    }

    #[test]
    fn base64_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"http://127.0.0.1:8080/v1"), "aHR0cDovLzEyNy4wLjAuMTo4MDgwL3Yx");
    }

    #[test]
    fn log_filter_pause_and_live_rate() {
        let info = Info {
            alias: "a".into(),
            model: "m.gguf".into(),
            mmproj: String::new(),
            endpoint: "h:1".into(),
            install: "i".into(),
            backend: "b".into(),
            version: "v".into(),
            settings: vec![("ngl".into(), "auto".into())],
            router: false,
            host: String::new(),
        };
        // the run file round-trips
        let back: Info = serde_json::from_str(&serde_json::to_string(&info).unwrap()).unwrap();
        assert_eq!(back.settings, info.settings);
        let mut d = Dashboard::new(info, PathBuf::from("x.log"));
        d.feed("0.00.1 I srv    load_model: loading model 'm.gguf'");
        d.feed("0.00.2 W srv    something odd");
        d.paused = true;
        d.feed("0.00.3 I slot   launch_slot_: id  0 | task 1 | processing task");
        assert_eq!(d.scroll, 1); // paused: the view stays where it was
        d.only_warn = true;
        d.feed("0.00.4 I srv    not a warning");
        assert_eq!(d.scroll, 1); // hidden by the filter: nothing moves
        d.follow();
        assert_eq!((d.scroll, d.paused), (0, false));
        let live = |tot: &str, busy: u64| Metrics {
            health: "ok".into(),
            prom: parse_prom(&format!("llamacpp:tokens_predicted_total {tot}")),
            slots: vec![Slot { id: 0, n_ctx: 10, used: 0, decoded: busy, busy: busy > 0 }],
            ..Metrics::default()
        };
        d.metrics(live("100", 0));
        d.metrics(live("100", 50)); // a running task counts before it ends
        assert!(d.live.back().is_some_and(|&r| r > 0.0));
    }
}
