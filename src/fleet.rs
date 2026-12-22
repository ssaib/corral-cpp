//! The fleet: everything running that this Corral sees (its servers, routers with their models
//! as children, servers on linked computers), in one cheap snapshot for the control room and the
//! CLI; plus what keeps routers in shape (events, rules), the alerts, the planner, the history.
//! Logic only: the screens draw it, the CLI prints it.
//!
//! # API (what the control room and the CLI use)
//!
//! * `snapshot(&servers, &state) -> Fleet`: no I/O, from what each `Server`'s poller already
//!   read (call it every frame). `probe(&server::running_now(), &state) -> Fleet`: the same for
//!   a one-shot command (`corral ps`, `top`, `status --prom`), blocking, ~2 s per server at most;
//!   there a server's key is its pid, so `top` can match the items of two probes.
//!   A `Fleet` is `items` in tree order (a router, then its models: `Item::parent`), `devices`
//!   (this computer's GPUs and RAM, with the items that hold memory there) and totals; it
//!   serializes to JSON for `--json` (`Fleet::json`). Every number that isn't known is None ("n/a"
//!   on screen, never 0); memory says where it comes from (`MemSource`).
//! * Routers: `Server::watch_model(Some(id))` reads that model's slots (context per slot);
//!   `Server::control()` loads and unloads models so that Corral knows the user asked (not an
//!   eviction, and a pin doesn't fight it); `Server::set_rules(..)` / `apply_rules(&mut servers,
//!   &state)` hand the profile's `router::Rule`s (pin, ttl) to the supervisor, which applies them
//!   only in the Corral in charge of the router (`Server::in_charge`). `router::set_rule`,
//!   `router::set_model_gpu` change them in the state.
//! * `alerts::since(seq)` / `alerts::recent(n)`: crashes, out of memory, evictions, failed
//!   loads, growing queues, restarts given up, rules applied; `alerts::read(&alerts::events_path(),
//!   n)` for the CLI.
//! * `planner::plan(&need, &fleet, &lighter, margins)`: fits / fits after unloading these
//!   (least recently used first, never pinned) / doesn't fit (and the lighter preset that would);
//!   `planner::need_*` estimate a model's memory (measured by the router, llama-fit-params, or
//!   the file's size).
//! * `history::summary(&history::dir(), unix_now(), Span::Day)`: per model, the last 24 h / 7 d
//!   / 30 d (requests, tokens, average speeds, errors, peak memory).

pub mod alerts;
pub mod history;
pub mod planner;
pub mod policy;
pub mod sse;
pub mod supervise;

use std::collections::BTreeMap;
use std::time::Instant;

use serde::Serialize;
use serde_json::Value;

use crate::common::*;
use crate::dashboard::{Dashboard, ModelLog, STEPS, Tone};
use crate::gpu::Gpu;
use crate::router::{self, Profile, Status};
use crate::server::{RunFile, Server};
pub use supervise::Source;

/// Where a figure of memory comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemSource {
    /// llama.cpp measured it (the router's `memory`)
    Measured,
    /// what the driver / the OS says the process holds
    Process,
    /// worked out without loading it (llama-fit-params, the file's size)
    Estimated,
    #[default]
    Unknown,
}

impl MemSource {
    pub fn label(self) -> &'static str {
        match self {
            MemSource::Measured => tr!("measured by llama.cpp", "misurata da llama.cpp"),
            MemSource::Process => tr!("per process, from the driver", "per processo, dal driver"),
            MemSource::Estimated => tr!("estimated", "stimata"),
            MemSource::Unknown => tr!("n/a", "n/d"),
        }
    }
}

/// A place memory is held in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Dev {
    /// this computer's GPU n (in the driver's order)
    Gpu(usize),
    /// on the GPUs, which ones not known
    Gpus,
    Ram,
}

/// The device of a router's memory entry: "CUDA1", "Vulkan0", "ROCm0", "Metal" are GPUs (the
/// number in the name), the host and its buffer types RAM.
pub fn dev_of(kind: &str, name: &str) -> Dev {
    if kind != "device" {
        return Dev::Ram;
    }
    let digits: String =
        name.chars().rev().take_while(char::is_ascii_digit).collect::<Vec<_>>().into_iter().rev().collect();
    digits.parse().map_or(Dev::Gpu(0), Dev::Gpu)
}

/// Some memory on one device.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Mem {
    pub dev: Dev,
    /// None: the source doesn't say (Windows' WDDM per process)
    pub bytes: Option<u64>,
    pub source: MemSource,
}

/// A speed now and over the last five minutes, tokens per second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Rate {
    pub now: Option<f64>,
    pub avg: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Server,
    Router,
    /// a model of a router
    Model,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum State {
    Loading {
        progress: Option<f64>,
    },
    /// up and answering (a router's model: loaded)
    #[default]
    Ready,
    Sleeping,
    Unloaded,
    Downloading {
        progress: Option<f64>,
    },
    /// a router's model that failed to load or died
    Failed {
        code: Option<i64>,
    },
    Stopping,
    Ended {
        code: Option<i32>,
    },
    /// a server on another computer whose link dropped
    Lost,
}

impl State {
    pub fn label(&self) -> String {
        let pct = |p: &Option<f64>| p.map_or(String::new(), |p| format!(" {:.0}%", p * 100.0));
        match self {
            State::Loading { progress } => format!("{}{}", tr!("loading", "caricamento"), pct(progress)),
            State::Ready => tr!("ready", "pronto").into(),
            State::Sleeping => tr!("sleeping", "sospeso").into(),
            State::Unloaded => tr!("not loaded", "non caricato").into(),
            State::Downloading { progress } => format!("{}{}", tr!("downloading", "download"), pct(progress)),
            State::Failed { code: Some(c) } => trf!("failed (code {c})", "fallito (codice {c})"),
            State::Failed { code: None } => tr!("failed", "fallito").into(),
            State::Stopping => tr!("stopping", "in arresto").into(),
            State::Ended { code: Some(c) } if *c != 0 => trf!("ended (code {c})", "terminato (codice {c})"),
            State::Ended { .. } => tr!("ended", "terminato").into(),
            State::Lost => tr!("disconnected", "scollegato").into(),
        }
    }

    pub fn tone(&self) -> Tone {
        match self {
            State::Ready => Tone::Good,
            State::Loading { .. } | State::Downloading { .. } | State::Stopping | State::Lost => Tone::Warning,
            State::Failed { .. } => Tone::Bad,
            State::Ended { code: Some(c) } if *c != 0 => Tone::Bad,
            State::Sleeping | State::Unloaded | State::Ended { .. } => Tone::Info,
        }
    }

    /// It holds a model in memory.
    pub fn holds_memory(&self) -> bool {
        matches!(self, State::Ready | State::Sleeping | State::Loading { .. })
    }
}

/// A slot's context: tokens used of its size.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct SlotCtx {
    pub used: u64,
    pub total: u64,
    pub busy: bool,
}

/// A single server, a router, or a router's model.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Item {
    /// stable while it runs: "<server id>", or "<server id>/<model id>" for a router's model
    pub key: String,
    pub server_id: u64,
    pub kind: Kind,
    /// a router's model: its router's key
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// the computer it runs on ("" = this one)
    pub host: String,
    /// the alias, the profile, the model's id
    pub name: String,
    /// what clients send as "model" ("" for a router)
    pub model_id: String,
    pub file: String,
    pub quant: String,
    pub preset: String,
    #[serde(flatten)]
    pub state: State,
    /// where clients reach it (a router's model: through its router)
    pub endpoint: String,
    /// its processes on this computer (a router: itself and its models)
    pub pids: Vec<u32>,
    pub uptime_s: Option<u64>,
    /// since its last request
    pub idle_s: Option<u64>,
    /// busy / total; None when not known
    pub slots: Option<(usize, usize)>,
    /// each slot's context (only when read: a single server always, a router's model when watched)
    pub ctx: Vec<SlotCtx>,
    /// requests waiting for a slot, requests being processed
    pub queue: Option<u64>,
    pub processing: Option<u64>,
    pub prompt_tps: Rate,
    pub gen_tps: Rate,
    pub requests: Option<u64>,
    pub tokens_in: Option<u64>,
    pub tokens_out: Option<u64>,
    /// seconds llama-server spent generating `tokens_out` (its own average: tokens_out / gen_secs)
    pub gen_secs: Option<f64>,
    pub errors: u64,
    pub warnings: u64,
    pub memory: Vec<Mem>,
    pub pinned: bool,
    pub ttl_min: Option<u32>,
    /// a router: where its models' states come from
    #[serde(skip_serializing_if = "Option::is_none")]
    pub events: Option<Source>,
}

impl Item {
    /// Bytes it holds on `dev` (None: not known, or nothing there).
    #[allow(dead_code)] // only the tests use it so far
    pub fn bytes_on(&self, dev: Dev) -> Option<u64> {
        self.memory.iter().filter(|m| m.dev == dev).filter_map(|m| m.bytes).reduce(|a, b| a + b)
    }

    /// Bytes it holds on the GPUs in all.
    pub fn vram(&self) -> Option<u64> {
        self.memory.iter().filter(|m| m.dev != Dev::Ram).filter_map(|m| m.bytes).reduce(|a, b| a + b)
    }
}

/// A GPU, or the RAM, and who holds what on it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Device {
    /// Dev::Gpu(n) or Dev::Ram
    pub dev: Option<Dev>,
    pub name: String,
    /// MiB; None for the RAM's total (not read here)
    pub total_mib: Option<u64>,
    pub used_mib: Option<u64>,
    pub free_mib: Option<u64>,
    pub busy: Option<u32>,
    /// (item key, bytes) of the items that hold memory on it
    pub users: Vec<(String, u64)>,
}

/// Everything running, at one moment.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Fleet {
    /// unix time
    pub at: u64,
    pub items: Vec<Item>,
    pub devices: Vec<Device>,
    pub servers: usize,
    /// router models loaded, and single servers up
    pub models_up: usize,
    /// requests waiting for a slot, everywhere
    pub queued: u64,
}

impl Fleet {
    pub fn get(&self, key: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.key == key)
    }

    /// A router's models.
    #[allow(dead_code)] // only the tests use it: the control room walks `items` in tree order
    pub fn children<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a Item> + 'a {
        self.items.iter().filter(move |i| i.parent.as_deref() == Some(key))
    }

    /// For `--json`: what `Fleet` serializes to.
    pub fn json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// What the aggregation reads of one server.
pub struct Observed<'a> {
    pub id: u64,
    pub pid: u32,
    pub host: &'a str,
    pub dash: &'a Dashboard,
    /// a stop was asked for and it hasn't ended yet
    pub stopping: bool,
    /// the preset it was started with ("" = not known)
    pub preset: &'a str,
    pub state: &'a crate::common::State,
    pub now: Instant,
}

fn secs_since(t: Option<Instant>, now: Instant) -> Option<u64> {
    t.map(|t| now.saturating_duration_since(t).as_secs())
}

fn prom_u64(p: &BTreeMap<String, f64>, k: &str) -> Option<u64> {
    p.get(k).map(|v| v.max(0.0) as u64)
}

fn positive(v: f64) -> Option<f64> {
    (v > 0.0).then_some(v)
}

/// A router's model's state.
pub fn model_state(s: &Status) -> State {
    if s.failed {
        return State::Failed { code: s.exit };
    }
    match s.state.as_str() {
        "loaded" => State::Ready,
        "sleeping" => State::Sleeping,
        "loading" => State::Loading { progress: s.progress },
        "downloading" => State::Downloading { progress: s.progress },
        _ => State::Unloaded,
    }
}

fn server_state(o: &Observed) -> State {
    let d = o.dash;
    if d.lost {
        State::Lost
    } else if let Some(code) = d.exit_code {
        State::Ended { code: (code != -1).then_some(code) }
    } else if o.stopping {
        State::Stopping
    } else if d.url.is_some() || d.m.health == "ok" {
        State::Ready
    } else {
        State::Loading { progress: Some(d.done as f64 / STEPS.len() as f64) }
    }
}

/// The memory of a process: VRAM (MiB from the driver, None = not said) and RAM (bytes).
/// No GPU on this computer (`gpus` 0) and no reading: nothing on a GPU (none, not "not known").
/// A GPU whose per-process memory can't be read (Windows' WDDM) stays "not known".
fn process_memory(vram_mib: Option<Option<u64>>, ram: Option<u64>, gpus: usize) -> Vec<Mem> {
    let mut out = vec![];
    let dev = if gpus == 1 { Dev::Gpu(0) } else { Dev::Gpus };
    match vram_mib {
        Some(Some(mib)) => out.push(Mem { dev, bytes: Some(mib << 20), source: MemSource::Process }),
        Some(None) if gpus > 0 => out.push(Mem { dev, bytes: None, source: MemSource::Process }),
        _ if gpus > 0 => out.push(Mem { dev, bytes: None, source: MemSource::Unknown }),
        _ => {}
    }
    out.push(Mem {
        dev: Dev::Ram,
        bytes: ram,
        source: if ram.is_some() { MemSource::Process } else { MemSource::Unknown },
    });
    out
}

/// A router model's memory: what llama.cpp measured once it loaded, else its process's.
fn model_memory(s: &Status, gpus: usize) -> Vec<Mem> {
    if let Some(u) = s.memory.as_ref().and_then(|m| m.effective.as_ref()) {
        let mut per: BTreeMap<Dev, u64> = BTreeMap::new();
        for d in &u.devices {
            *per.entry(dev_of(&d.kind, &d.name)).or_default() += d.bytes();
        }
        return per.into_iter().map(|(dev, b)| Mem { dev, bytes: Some(b), source: MemSource::Measured }).collect();
    }
    if s.pid.is_none() {
        return vec![];
    }
    process_memory(Some(s.vram), s.ram, gpus)
}

fn slots_of(log: Option<&ModelLog>, read: &[crate::server::Slot]) -> (Option<(usize, usize)>, Vec<SlotCtx>) {
    if !read.is_empty() {
        let ctx: Vec<SlotCtx> = read.iter().map(|s| SlotCtx { used: s.used, total: s.n_ctx, busy: s.busy }).collect();
        return (Some((ctx.iter().filter(|c| c.busy).count(), ctx.len())), ctx);
    }
    let slots = log.filter(|l| l.n_slots > 0).map(|l| (l.busy.len().min(l.n_slots), l.n_slots));
    (slots, vec![])
}

/// The items of one server: itself, and a router's models after it.
pub fn items(o: &Observed) -> Vec<Item> {
    let d = o.dash;
    let m = &d.m;
    let key = o.id.to_string();
    let local = o.host.is_empty();
    let gpus = m.gpus.iter().filter(|g| g.host.is_empty()).count();
    let own = d.own_log();
    // counts from the log only when it was read (`probe` doesn't read it): else not known
    let log_read = !d.lines.is_empty();
    let state = server_state(o);
    let up = state.holds_memory();
    let mut me = Item {
        key: key.clone(),
        server_id: o.id,
        kind: if d.info.router { Kind::Router } else { Kind::Server },
        host: o.host.into(),
        name: d.info.alias.clone(),
        endpoint: d.info.endpoint.clone(),
        pids: if local && o.pid != 0 { vec![o.pid] } else { vec![] },
        uptime_s: Some(d.uptime()),
        idle_s: secs_since(own.last_active, o.now),
        errors: d.errors,
        warnings: d.warns,
        state,
        events: d.info.router.then_some(m.source),
        ..Item::default()
    };
    if !d.info.router {
        me.model_id = d.info.alias.clone();
        me.file = d.info.model.clone();
        me.quant = crate::hub::quant_of(&d.info.model).unwrap_or_default();
        me.preset = o.preset.into();
        (me.slots, me.ctx) = slots_of(Some(own), if up { &m.slots } else { &[] });
        me.queue = prom_u64(&m.prom, "requests_deferred");
        me.processing = prom_u64(&m.prom, "requests_processing");
        let (pp, tg) = own.window.rates(o.now);
        me.prompt_tps = Rate { now: positive(own.last_pp), avg: pp };
        me.gen_tps = Rate { now: d.live.back().copied().filter(|_| up), avg: tg };
        me.requests = log_read.then_some(own.totals.requests.max(d.requests));
        me.tokens_in = prom_u64(&m.prom, "prompt_tokens_total").or(log_read.then_some(own.totals.prompt_tokens));
        me.tokens_out = prom_u64(&m.prom, "tokens_predicted_total").or(log_read.then_some(own.totals.gen_tokens));
        me.gen_secs = m.prom.get("tokens_predicted_seconds_total").copied();
        if up {
            me.memory = if local {
                process_memory(Some(m.vram), m.ram, gpus)
            } else {
                process_memory(Some(m.vram), None, m.gpus.len())
            };
        }
        return vec![me];
    }
    // a router: its own process, then its models
    if up && local {
        me.memory = process_memory(m.vram_pids.get(&o.pid).copied(), m.ram, gpus);
    }
    let profile: Option<&Profile> = o.state.routers.get(&d.info.alias);
    let mut out = vec![];
    for s in &m.models {
        let log = d.model_log(&s.id);
        let entry = profile.and_then(|p| p.models.iter().find(|e| e.id == s.id));
        let rule = profile.and_then(|p| p.rules.get(&s.id));
        let file = if s.file.is_empty() { entry.map(|e| e.model.clone()).unwrap_or_default() } else { s.file.clone() };
        let preset = match entry {
            Some(e) if !e.preset.is_empty() => e.preset.clone(),
            Some(e) => crate::preset::preset_name(o.state, std::path::Path::new(&e.model)),
            None => String::new(),
        };
        let st = model_state(s);
        let loaded = matches!(st, State::Ready | State::Sleeping);
        let (slots, ctx) = slots_of(log.filter(|_| loaded), &s.slots);
        let (pp, tg) = log.map_or((None, None), |l| l.window.rates(o.now));
        let last = s.last_active.max(log.and_then(|l| l.last_active));
        out.push(Item {
            key: format!("{key}/{}", s.id),
            server_id: o.id,
            kind: Kind::Model,
            parent: Some(key.clone()),
            host: o.host.into(),
            name: s.id.clone(),
            model_id: s.id.clone(),
            quant: if s.quant.is_empty() { crate::hub::quant_of(&file).unwrap_or_default() } else { s.quant.clone() },
            file,
            preset,
            endpoint: d.info.endpoint.clone(),
            pids: s.pid.into_iter().collect(),
            uptime_s: secs_since(s.loaded_at, o.now),
            idle_s: secs_since(last, o.now),
            slots,
            ctx,
            queue: prom_u64(&s.prom, "requests_deferred"),
            processing: prom_u64(&s.prom, "requests_processing"),
            prompt_tps: Rate { now: log.and_then(|l| positive(l.last_pp)), avg: pp },
            gen_tps: Rate { now: d.model_tps.get(&s.id).copied().filter(|_| loaded), avg: tg },
            requests: log.map(|l| l.totals.requests),
            tokens_in: prom_u64(&s.prom, "prompt_tokens_total").or(log.map(|l| l.totals.prompt_tokens)),
            tokens_out: prom_u64(&s.prom, "tokens_predicted_total").or(log.map(|l| l.totals.gen_tokens)),
            gen_secs: s.prom.get("tokens_predicted_seconds_total").copied(),
            errors: log.map_or(0, |l| l.totals.errors),
            warnings: log.map_or(0, |l| l.warns),
            memory: if loaded || matches!(st, State::Loading { .. }) { model_memory(s, gpus) } else { vec![] },
            pinned: rule.is_some_and(|r| r.pin),
            ttl_min: rule.and_then(|r| r.ttl_min),
            state: st,
            events: None,
        });
    }
    // the router's row sums up its models
    let sum = |f: &dyn Fn(&Item) -> Option<u64>| out.iter().filter_map(f).reduce(|a, b| a + b);
    me.queue = sum(&|i| i.queue);
    me.processing = sum(&|i| i.processing);
    me.requests = sum(&|i| i.requests);
    me.tokens_in = sum(&|i| i.tokens_in);
    me.tokens_out = sum(&|i| i.tokens_out);
    me.gen_tps.now = out.iter().filter_map(|i| i.gen_tps.now).reduce(|a, b| a + b);
    me.idle_s = out.iter().filter_map(|i| i.idle_s).min();
    me.pids.extend(out.iter().flat_map(|i| i.pids.iter().copied()));
    std::iter::once(me).chain(out).collect()
}

/// The devices of this computer (`gpus` from the shared sampler, `ram_free` in bytes) with who
/// holds what on each; the totals.
pub fn assemble(items: Vec<Item>, gpus: &[Gpu], ram_free: Option<u64>) -> Fleet {
    let mut devices: Vec<Device> = gpus
        .iter()
        .filter(|g| g.host.is_empty())
        .enumerate()
        .map(|(i, g)| Device {
            dev: Some(Dev::Gpu(i)),
            name: g.name.clone(),
            total_mib: Some(g.total),
            used_mib: Some(g.used),
            free_mib: Some(g.total.saturating_sub(g.used)),
            busy: g.busy,
            users: vec![],
        })
        .collect();
    devices.push(Device {
        dev: Some(Dev::Ram),
        name: "RAM".into(),
        free_mib: ram_free.map(|b| b >> 20),
        ..Device::default()
    });
    for i in items.iter().filter(|i| i.host.is_empty()) {
        for m in &i.memory {
            let (Some(b), Some(d)) = (m.bytes.filter(|&b| b > 0), devices.iter_mut().find(|d| d.dev == Some(m.dev)))
            else {
                continue;
            };
            d.users.push((i.key.clone(), b));
        }
    }
    let servers = items.iter().filter(|i| i.kind != Kind::Model).count();
    let models_up =
        items.iter().filter(|i| i.kind != Kind::Router && matches!(i.state, State::Ready | State::Sleeping)).count();
    let queued = items.iter().filter(|i| i.kind != Kind::Router).filter_map(|i| i.queue).sum();
    Fleet { at: unix_now(), items, devices, servers, models_up, queued }
}

/// The fleet from the servers this Corral watches: no I/O, read every frame if you like.
pub fn snapshot(servers: &[Server], state: &crate::common::State) -> Fleet {
    let now = Instant::now();
    let mut items = vec![];
    for s in servers {
        items.extend(self::items(&s.observed(state, now)));
    }
    // the GPUs as the last poll of a local server saw them (they share one sampler)
    let local = servers.iter().find(|s| s.host().is_none() && !s.dash.m.gpus.is_empty());
    let gpus = local.map(|s| s.dash.m.gpus.clone()).unwrap_or_default();
    let ram = local.and_then(|s| s.dash.m.ram_free);
    assemble(items, &gpus, ram)
}

/// The fleet from the run files of the servers running here (`server::running_now`), asked once
/// each: for the CLI. Blocking: up to a few seconds per server that doesn't answer.
pub fn probe(runs: &[RunFile], state: &crate::common::State) -> Fleet {
    let now = Instant::now();
    let sample = crate::gpu::sample();
    let mut items = vec![];
    for r in runs {
        let mut dash = Dashboard::new(r.info.clone(), r.log.clone());
        let age = std::time::Duration::from_secs(unix_now().saturating_sub(r.started));
        dash.t0 = now.checked_sub(age).unwrap_or(now);
        dash.metrics(crate::server::probe_metrics(r, &sample));
        let preset = r.info.preset().to_string();
        let o = Observed {
            // the pid: the keys stay the same from one probe to the next (`corral top`)
            id: r.pid as u64,
            pid: r.pid,
            host: "",
            dash: &dash,
            stopping: false,
            preset: &preset,
            state,
            now,
        };
        items.extend(self::items(&o));
    }
    assemble(items, &sample.gpus, Some(ram_available()))
}

/// Hand every router its profile's rules (call it after starting or adopting servers, and after
/// the rules changed in `state`).
pub fn apply_rules(servers: &mut [Server], state: &crate::common::State) {
    for s in servers.iter_mut().filter(|s| s.dash.info.router && s.host().is_none()) {
        let rules = state.routers.get(&s.dash.info.alias).map(|p| p.rules.clone()).unwrap_or_default();
        s.set_rules(rules);
    }
}

/// The router models (of profile `name`) whose memory the router measured: (id, MemoryUse).
#[allow(dead_code)] // not used yet: the control room's start reads one router's `Status` itself
pub fn measured(models: &[Status]) -> Vec<(&str, &router::MemoryUse)> {
    models.iter().filter_map(|s| Some((s.id.as_str(), s.memory.as_ref()?.effective.as_ref()?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::Info;
    use crate::server::{Metrics, Slot};
    use std::path::PathBuf;
    use std::time::Duration;

    fn info(alias: &str, router: bool) -> Info {
        Info {
            alias: alias.into(),
            model: if router { "2 modelli".into() } else { "/m/Qwen3-8B-UD-Q4_K_XL.gguf".into() },
            endpoint: "127.0.0.1:8080".into(),
            router,
            ..Info::default()
        }
    }

    fn observed<'a>(id: u64, dash: &'a Dashboard, state: &'a crate::common::State, now: Instant) -> Observed<'a> {
        Observed { id, pid: 100 + id as u32, host: "", dash, stopping: false, preset: "max", state, now }
    }

    #[test]
    fn a_single_server_from_its_log_and_its_api() {
        let state = crate::common::State::default();
        let mut d = Dashboard::new(info("qwen", false), PathBuf::from("x.log"));
        d.feed("0.00.1 I srv    load_model: initializing, n_slots = 2, n_ctx_slot = 4096");
        d.feed("0.00.2 I srv  server_on_li: listening on http://127.0.0.1:8080");
        d.feed("0.05.1 I slot print_timing: id  0 | task 7 | prompt eval time =      20.00 ms /    25 tokens (    0.80 ms per token,  1250.00 tokens per second)");
        d.feed("0.05.2 I slot print_timing: id  0 | task 7 |        eval time =     100.00 ms /     4 tokens (   25.00 ms per token,    40.00 tokens per second)");
        d.feed("0.05.3 W srv  something odd");
        let m = Metrics {
            health: "ok".into(),
            slots: vec![
                Slot { id: 0, n_ctx: 4096, used: 300, decoded: 3, busy: true },
                Slot { id: 1, n_ctx: 4096, used: 0, decoded: 0, busy: false },
            ],
            prom: crate::server::parse_prom(
                "llamacpp:requests_deferred 2\nllamacpp:requests_processing 1\nllamacpp:tokens_predicted_total 340\nllamacpp:tokens_predicted_seconds_total 8.5\n",
            ),
            gpus: vec![Gpu { name: "RTX".into(), used: 9000, total: 12000, ..Gpu::default() }],
            vram: Some(5120),
            ram: Some(2 << 30),
            ..Metrics::default()
        };
        d.metrics(m.clone());
        let now = Instant::now();
        let items = items(&observed(1, &d, &state, now));
        assert_eq!(items.len(), 1);
        let i = &items[0];
        assert_eq!((i.key.as_str(), i.kind, i.state.clone()), ("1", Kind::Server, State::Ready));
        assert_eq!((i.quant.as_str(), i.preset.as_str(), i.model_id.as_str()), ("UD-Q4_K_XL", "max", "qwen"));
        assert_eq!((i.slots, i.ctx.len(), i.ctx[0].used), (Some((1, 2)), 2, 300));
        assert_eq!((i.queue, i.processing), (Some(2), Some(1)));
        assert_eq!((i.requests, i.tokens_out, i.gen_secs), (Some(1), Some(340), Some(8.5)), "the API's totals first");
        assert_eq!((i.prompt_tps.now, i.gen_tps.avg), (Some(1250.0), Some(40.0)));
        assert_eq!((i.warnings, i.pids.clone()), (1, vec![101]));
        assert_eq!(i.memory[0], Mem { dev: Dev::Gpu(0), bytes: Some(5120 << 20), source: MemSource::Process });
        assert_eq!(i.bytes_on(Dev::Ram), Some(2 << 30));
        let fleet = assemble(items, &m.gpus, Some(8 << 30));
        assert_eq!((fleet.servers, fleet.models_up, fleet.queued), (1, 1, 2));
        assert_eq!(fleet.devices[0].users, [("1".to_string(), 5120 << 20)]);
        assert_eq!((fleet.devices[0].free_mib, fleet.devices[1].free_mib), (Some(3000), Some(8192)));
        let json = fleet.json();
        assert_eq!(json["items"][0]["state"], "ready");
        assert_eq!(json["items"][0]["memory"][0]["source"], "process");
    }

    #[test]
    fn a_router_and_its_models_from_get_models() {
        let mut state = crate::common::State::default();
        let mut prof = Profile::default();
        prof.models.push(router::Entry {
            id: "coder".into(),
            model: "/m/Coder-Q8_0.gguf".into(),
            preset: "lite".into(),
            startup: true,
        });
        router::set_rule(&mut prof, "chat", router::Rule { pin: true, ttl_min: None });
        state.routers.insert("coding".into(), prof);
        let v: Value = serde_json::from_str(
            r#"{"data":[{"id":"coder","status":{"value":"loaded","args":["s","--port","4001"]},
              "meta":{"ftype":"Q8_0"},
              "memory":{"status":"measured","effective":{"n_ctx":4096,"devices":[
                {"kind":"device","name":"CUDA0","model":4000000000,"context":500000000,"compute":100000000},
                {"kind":"host","name":"Host","model":100000000,"context":0,"compute":10000000}]}}},
            {"id":"chat","status":{"value":"loading"}},
            {"id":"emb","status":{"value":"unloaded","failed":true,"exit_code":1}}]}"#,
        )
        .unwrap();
        let mut models = router::parse_models(&v);
        let now = Instant::now();
        models[0].prom =
            crate::server::parse_prom("llamacpp:requests_deferred 1\nllamacpp:tokens_predicted_total 50\n");
        models[0].loaded_at = Some(now - Duration::from_secs(90));
        models[0].last_active = Some(now - Duration::from_secs(30));
        models[1].progress = Some(0.5);
        let mut d = Dashboard::new(info("coding", true), PathBuf::from("r.log"));
        d.feed("0.0 I srv load: spawning server instance with name=coder on port 4001");
        d.feed("[4001] 0.1 I srv load_model: initializing, n_slots = 2, n_ctx_slot = 4096");
        d.feed("[4001] 0.2 I srv  server_on_li: listening on http://127.0.0.1:4001");
        d.feed("0.3 I srv  server_on_li: listening on http://127.0.0.1:8080");
        d.metrics(Metrics {
            health: "ok".into(),
            models,
            source: Source::Events,
            gpus: vec![Gpu { name: "RTX".into(), used: 6000, total: 12000, ..Gpu::default() }],
            ram: Some(50 << 20),
            vram_pids: BTreeMap::from([(101, Some(300))]),
            ..Metrics::default()
        });
        let items = items(&observed(1, &d, &state, now));
        let keys: Vec<&str> = items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, ["1", "1/coder", "1/chat", "1/emb"]);
        let (r, coder, chat, emb) = (&items[0], &items[1], &items[2], &items[3]);
        assert_eq!((r.kind, r.events, r.queue, r.tokens_out), (Kind::Router, Some(Source::Events), Some(1), Some(50)));
        assert_eq!(r.bytes_on(Dev::Gpu(0)), Some(300 << 20), "the router's own process only");
        assert_eq!(r.idle_s, Some(30));
        assert_eq!((coder.parent.as_deref(), coder.preset.as_str(), coder.quant.as_str()), (Some("1"), "lite", "Q8_0"));
        assert_eq!((coder.slots, coder.uptime_s, coder.idle_s), (Some((0, 2)), Some(90), Some(30)));
        assert_eq!(coder.bytes_on(Dev::Gpu(0)), Some(4_600_000_000));
        assert_eq!(coder.bytes_on(Dev::Ram), Some(110_000_000));
        assert!(coder.memory.iter().all(|m| m.source == MemSource::Measured));
        assert_eq!((chat.state.clone(), chat.pinned), (State::Loading { progress: Some(0.5) }, true));
        assert_eq!(chat.state.label(), "caricamento 50%");
        assert_eq!(emb.state, State::Failed { code: Some(1) });
        assert_eq!(emb.state.tone(), Tone::Bad);
        assert!(emb.memory.is_empty());
        let fleet = assemble(items, &[Gpu { name: "RTX".into(), used: 6000, total: 12000, ..Gpu::default() }], None);
        assert_eq!(fleet.children("1").count(), 3);
        assert_eq!((fleet.servers, fleet.models_up, fleet.queued), (1, 1, 1));
        let users: Vec<&str> = fleet.devices[0].users.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(users, ["1", "1/coder"]);
    }

    #[test]
    fn ended_lost_and_loading_servers() {
        let state = crate::common::State::default();
        let now = Instant::now();
        let mut d = Dashboard::new(info("x", false), PathBuf::from("x.log"));
        d.feed("0.00.1 I srv    load_model: loading model 'm.gguf'");
        let i = &items(&observed(2, &d, &state, now))[0];
        assert!(matches!(i.state, State::Loading { progress: Some(p) } if p > 0.0));
        assert!(i.slots.is_none() && i.memory.iter().all(|m| m.bytes.is_none() || m.dev == Dev::Ram));
        d.finished(Some(1));
        let i = &items(&observed(2, &d, &state, now))[0];
        assert_eq!((i.state.clone(), i.memory.len()), (State::Ended { code: Some(1) }, 0));
        assert_eq!(i.state.label(), "terminato (codice 1)");
        d.lost("ssh: closed");
        assert_eq!(items(&observed(2, &d, &state, now))[0].state, State::Lost);
        let y = Dashboard::new(info("y", false), PathBuf::from("y"));
        let o = Observed { stopping: true, ..observed(3, &y, &state, now) };
        assert_eq!(items(&o)[0].state, State::Stopping);
        // on Windows (WDDM) the driver doesn't say a process's VRAM: n/a, never 0
        let mem = process_memory(Some(None), None, 2);
        assert_eq!(mem[0], Mem { dev: Dev::Gpus, bytes: None, source: MemSource::Process });
        assert_eq!(mem[1].source, MemSource::Unknown);
        assert_eq!(MemSource::Unknown.label(), "n/d");
        let mem = process_memory(None, None, 1);
        assert_eq!(mem[0], Mem { dev: Dev::Gpu(0), bytes: None, source: MemSource::Unknown });
    }

    /// A computer with no GPU at all: nothing on a GPU ("—" in `corral ps`), not "not known".
    #[test]
    fn no_gpu_no_vram() {
        for vram in [None, Some(None)] {
            let mem = process_memory(vram, Some(1 << 30), 0);
            assert_eq!(mem, [Mem { dev: Dev::Ram, bytes: Some(1 << 30), source: MemSource::Process }]);
        }
        let mem = process_memory(Some(Some(512)), None, 0);
        assert_eq!(mem[0], Mem { dev: Dev::Gpus, bytes: Some(512 << 20), source: MemSource::Process });
    }

    /// Against a real router with a model loaded (CORRAL_REAL_ROUTER=http://127.0.0.1:PORT,
    /// CORRAL_REAL_ROUTER_PID=its pid): `cargo test real_router_probe -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_router_probe() {
        let (Ok(base), Ok(pid)) = (std::env::var("CORRAL_REAL_ROUTER"), std::env::var("CORRAL_REAL_ROUTER_PID")) else {
            return;
        };
        let run = RunFile { pid: pid.parse().unwrap(), base, info: info("real", true), ..RunFile::default() };
        let f = probe(&[run], &crate::common::State::default());
        eprintln!("{}", serde_json::to_string_pretty(&f.json()).unwrap());
        assert_eq!(f.items[0].key, pid, "keyed by its pid: the same in the next probe");
        let loaded: Vec<&Item> = f.items.iter().filter(|i| i.kind == Kind::Model && i.state == State::Ready).collect();
        assert!(!loaded.is_empty());
        for i in loaded {
            assert_eq!(i.pids.len(), 1, "its own process, found by its port: {i:?}");
            assert!(i.bytes_on(Dev::Ram).is_some_and(|b| b > 0), "{i:?}");
            assert!(i.memory.iter().all(|m| m.source == MemSource::Measured), "with --models-memory-margin");
            assert!(!i.quant.is_empty());
        }
    }

    #[test]
    fn devices_named_by_the_router() {
        assert_eq!(dev_of("device", "CUDA1"), Dev::Gpu(1));
        assert_eq!(dev_of("device", "Vulkan0"), Dev::Gpu(0));
        assert_eq!(dev_of("device", "Metal"), Dev::Gpu(0));
        assert_eq!(dev_of("host", "Host"), Dev::Ram);
        assert_eq!(dev_of("buffer_type", "CUDA_Host"), Dev::Ram);
    }
}
