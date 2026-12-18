//! A running router, watched from its server's poller thread (one `tick` a second): its models'
//! states from GET /models/sse as they change (GET /models every `LIST_EVERY` to catch up, and
//! every second when the build has no events), each loaded model's /metrics every
//! `METRICS_EVERY` (autoload=false), the slots of the one a screen watches (on the model's own
//! port: the router itself never sees the request), which process each model is and what it
//! holds, and Corral's rules (`policy`). What changed comes back as alerts.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::common::*;
use crate::fleet::alerts::Kind;
use crate::fleet::policy::{self, Action, Memo};
use crate::fleet::sse::{self, Event, Feed};
use crate::router::{self, Memory, Rule, Status};
use crate::server::Slot;

/// GET /models while the events flow: to catch what a reconnection missed.
const LIST_EVERY: Duration = Duration::from_secs(15);
/// A model's /metrics: each request may count as activity and keep it from sleeping (llama.cpp
/// issue #23096), so not every second.
pub const METRICS_EVERY: Duration = Duration::from_secs(5);
const PROCS_EVERY: Duration = Duration::from_secs(5);
/// An unload asked for this recently is not the router evicting the model.
const ASKED: Duration = Duration::from_secs(60);

/// Where the router's states come from.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    Connecting,
    /// GET /models/sse
    Events,
    /// the events dropped: GET /models every second until they're back
    Reconnecting,
    /// a build without events: GET /models every second
    Polling,
}

/// What the screens set for the supervisor, and it reads each tick.
#[derive(Default)]
pub struct Shared {
    /// the model whose slots to read (see `Server::watch_model`)
    pub watched: Mutex<Option<String>>,
    /// the rules to apply; None: this Corral isn't in charge of the router
    pub rules: Mutex<Option<BTreeMap<String, Rule>>>,
    /// models the user unloaded through this Corral, and when (not evictions; a pin waits)
    pub asked: Mutex<HashMap<String, Instant>>,
    /// the last request each model's log lines show (`Dashboard`)
    pub log_activity: Mutex<BTreeMap<String, Instant>>,
}

/// The router's API as the supervisor uses it (a fake one in the tests).
pub trait Api {
    fn models(&self) -> Option<Vec<Status>>;
    fn metrics(&self, id: &str) -> Option<BTreeMap<String, f64>>;
    /// the slots of model `id`, on its own `port` when there is one
    fn slots(&self, id: &str, port: Option<u16>) -> Option<Vec<Slot>>;
    /// load (or unload) model `id`; the answer comes later, through `failures`
    fn act(&self, id: &str, load: bool);
    fn failures(&self) -> Vec<(String, String)>;
}

/// An action that didn't work: (model id, why).
type Failure = (String, String);

/// The real one: the router's HTTP API.
pub struct Http {
    pub base: String,
    pub key: String,
    /// its models' own ports are reachable (the router runs on this computer)
    pub local: bool,
    done: (Sender<Failure>, Receiver<Failure>),
}

impl Http {
    pub fn new(base: &str, key: &str, local: bool) -> Self {
        Self { base: base.into(), key: key.into(), local, done: mpsc::channel() }
    }

    fn get(&self, url: &str) -> Option<ureq::Response> {
        let r = HTTP.get(url).timeout(Duration::from_secs(2));
        let r = if self.key.is_empty() { r } else { r.set("Authorization", &format!("Bearer {}", self.key)) };
        r.call().ok()
    }
}

impl Api for Http {
    fn models(&self) -> Option<Vec<Status>> {
        let v = self.get(&format!("{}/models", self.base))?.into_json().ok()?;
        Some(router::parse_models(&v))
    }

    fn metrics(&self, id: &str) -> Option<BTreeMap<String, f64>> {
        // autoload=false: asking an unloaded model's metrics would load it
        let text = self.get(&format!("{}/metrics?model={id}&autoload=false", self.base))?.into_string().ok()?;
        Some(crate::server::parse_prom(&text))
    }

    fn slots(&self, id: &str, port: Option<u16>) -> Option<Vec<Slot>> {
        let url = match port.filter(|_| self.local) {
            Some(p) => format!("http://127.0.0.1:{p}/slots"),
            None => format!("{}/slots?model={id}&autoload=false", self.base),
        };
        Some(crate::server::parse_slots(&self.get(&url)?.into_json().ok()?))
    }

    fn act(&self, id: &str, load: bool) {
        let (base, key, id, tx) = (self.base.clone(), self.key.clone(), id.to_string(), self.done.0.clone());
        thread::spawn(move || {
            let done = if load { router::load(&base, &key, &id) } else { router::unload(&base, &key, &id) };
            if let Err(e) = done {
                let _ = tx.send((id, e));
            }
        });
    }

    fn failures(&self) -> Vec<(String, String)> {
        self.done.1.try_iter().collect()
    }
}

fn loaded(state: &str) -> bool {
    matches!(state, "loaded" | "sleeping")
}

/// An event applied to the models it is about.
pub fn apply(models: &mut Vec<Status>, e: &Event, now: Instant) {
    let find = |models: &mut Vec<Status>, id: &str| -> usize {
        match models.iter().position(|m| m.id == id) {
            Some(i) => i,
            None => {
                models.push(Status { id: id.into(), ..Status::default() });
                models.len() - 1
            }
        }
    };
    match e {
        Event::Status { model, status, progress, exit, memory } => {
            let i = find(models, model);
            let m = &mut models[i];
            let was = loaded(&m.state);
            m.state = status.clone();
            m.progress = if matches!(status.as_str(), "loading" | "downloading") { *progress } else { None };
            if loaded(status) {
                (m.failed, m.exit) = (false, None);
                if !was {
                    (m.loaded_at, m.seen_at) = (Some(now), None);
                }
            } else {
                (m.loaded_at, m.seen_at) = (None, None);
            }
            if status == "loading" {
                (m.failed, m.exit) = (false, None);
            }
            if let Some(code) = exit {
                (m.exit, m.failed) = (Some(*code), *code != 0);
            }
            match memory {
                Some(u) => {
                    m.memory
                        .get_or_insert_with(|| Memory { status: "measured".into(), ..Memory::default() })
                        .effective = Some(u.clone())
                }
                None if status == "unloaded" => {
                    if let Some(mem) = m.memory.as_mut() {
                        mem.effective = None;
                    }
                }
                None => {}
            }
        }
        Event::Memory { model, memory } => {
            let i = find(models, model);
            let m = &mut models[i];
            let effective = memory.effective.clone().or_else(|| m.memory.as_ref().and_then(|x| x.effective.clone()));
            m.memory = Some(Memory { effective, ..memory.clone() });
        }
        Event::Download { model, progress } => {
            let i = find(models, model);
            (models[i].state, models[i].progress) = ("downloading".into(), *progress);
        }
        Event::Removed { model } => models.retain(|m| m.id != *model),
        Event::Reload => {}
    }
}

/// A fresh GET /models over what was known: what Corral learnt of each model stays.
pub fn merge(before: &[Status], list: Vec<Status>, now: Instant) -> Vec<Status> {
    list.into_iter()
        .map(|mut m| {
            let Some(b) = before.iter().find(|b| b.id == m.id) else {
                m.seen_at = loaded(&m.state).then_some(now); // loaded since when: not known
                return m;
            };
            m.prom = b.prom.clone();
            m.prom_at = b.prom_at;
            m.last_active = b.last_active;
            (m.loaded_at, m.seen_at) = match (loaded(&m.state), loaded(&b.state)) {
                (true, true) => (b.loaded_at, b.seen_at),
                (true, false) => (Some(now), None),
                (false, _) => (None, None),
            };
            if matches!(m.state.as_str(), "loading" | "downloading") && b.state == m.state {
                m.progress = b.progress;
            }
            if m.memory.is_none() && b.state == m.state {
                m.memory = b.memory.clone(); // without --models-memory-margin only the events say it
            }
            if loaded(&m.state) {
                (m.slots, m.pid, m.ram, m.vram) = (b.slots.clone(), b.pid, b.ram, b.vram);
            }
            m
        })
        .collect()
}

/// What changed between two looks at the models, worth an alert. `asked`: models someone here
/// unloaded on purpose; `went_loading`: models the events said started loading in between (one
/// that failed at once is no longer loading, but it took the room all the same).
pub fn changes(
    before: &[Status],
    after: &[Status],
    asked: &HashSet<String>,
    went_loading: &[String],
) -> Vec<(String, Kind)> {
    let mut out = vec![];
    // who is taking the room: a model loading now, or loaded since the last look
    let newcomers: Vec<&str> = after
        .iter()
        .filter(|a| {
            a.state == "loading" || (loaded(&a.state) && before.iter().any(|b| b.id == a.id && !loaded(&b.state)))
        })
        .map(|a| a.id.as_str())
        .chain(went_loading.iter().map(String::as_str))
        .collect();
    for a in after {
        let Some(b) = before.iter().find(|b| b.id == a.id) else { continue };
        let bad_exit = a.failed || a.exit.is_some_and(|c| c != 0);
        if loaded(&b.state) && a.state == "unloaded" {
            if bad_exit {
                let code = a.exit.unwrap_or(-1) as i32;
                out.push((a.id.clone(), Kind::Crashed { code, error: String::new() }));
            } else if !asked.contains(&a.id)
                && let Some(n) = newcomers.iter().find(|n| **n != a.id)
            {
                out.push((a.id.clone(), Kind::Evicted { by: n.to_string() }));
            }
        } else if a.state == "unloaded" && bad_exit && (b.state == "loading" || !b.failed) && !loaded(&b.state) {
            out.push((a.id.clone(), Kind::LoadFailed { code: a.exit }));
        }
    }
    out
}

/// Activity in a model's /metrics: its counters moved, or it has requests in hand.
pub fn active(before: &BTreeMap<String, f64>, now: &BTreeMap<String, f64>) -> bool {
    let get = |p: &BTreeMap<String, f64>, k: &str| p.get(k).copied().unwrap_or(0.0);
    let busy = get(now, "requests_processing") > 0.0 || get(now, "requests_deferred") > 0.0;
    let moved = ["prompt_tokens_total", "tokens_predicted_total", "n_decode_total"]
        .iter()
        .any(|k| !before.is_empty() && get(before, k) != get(now, k));
    busy || moved
}

pub struct Supervisor {
    pid: u32,
    local: bool,
    pub shared: Arc<Shared>,
    pub models: Vec<Status>,
    pub source: Source,
    feed: Option<Receiver<Feed>>,
    feeding: Arc<AtomicBool>,
    listed: Option<Instant>,
    list_now: bool,
    procs_at: Option<Instant>,
    memo: Memo,
    asked: HashMap<String, Instant>,
    /// how often a loaded model's /metrics is read (None: never, see `metrics_every`)
    pub metrics_every: Option<Duration>,
    /// the rules at the last tick (None: not in charge then), to see a pin set since
    last_rules: Option<BTreeMap<String, crate::router::Rule>>,
}

/// How often a router's loaded models may be asked their /metrics. Each request may count as
/// activity (llama.cpp issue #23096): with `--sleep-idle-seconds N` on the router's command line
/// they are asked less often than every N seconds, so an idle model still falls asleep (a
/// sleeping one is never asked); a one-shot `probe` (`corral ps`, `top`, `status --prom`, which
/// may run every 2 s) doesn't ask them at all then.
pub fn metrics_every(cmd: &[String], probe: bool) -> Option<Duration> {
    let idle = crate::server::flag_value(cmd, "--sleep-idle-seconds").and_then(|v| v.trim().parse::<i64>().ok());
    match idle.and_then(|n| u64::try_from(n).ok()).filter(|&n| n > 0) {
        None => Some(METRICS_EVERY),
        Some(_) if probe => None,
        Some(n) => Some(METRICS_EVERY.max(Duration::from_secs(n + n / 2 + 1))),
    }
}

impl Supervisor {
    /// `events`: follow GET /models/sse (`base`, `key`) in a thread of its own.
    pub fn new(base: &str, key: &str, pid: u32, local: bool, shared: Arc<Shared>, events: bool) -> Self {
        let feeding = Arc::new(AtomicBool::new(true));
        let feed = events.then(|| {
            let (tx, rx) = mpsc::channel();
            let (base, key, on) = (base.to_string(), key.to_string(), feeding.clone());
            thread::spawn(move || sse::follow(base, key, on, tx));
            rx
        });
        let source = if events { Source::Connecting } else { Source::Polling };
        Self {
            pid,
            local,
            shared,
            models: vec![],
            source,
            feed,
            feeding,
            listed: None,
            list_now: true,
            procs_at: None,
            memo: Memo::default(),
            asked: HashMap::new(),
            metrics_every: Some(METRICS_EVERY),
            last_rules: None,
        }
    }

    /// One look at the router at `now`; `vram`: MiB per pid from the GPU sampler. Returns the
    /// alerts, by model id.
    pub fn tick(&mut self, now: Instant, api: &dyn Api, vram: &BTreeMap<u32, Option<u64>>) -> Vec<(String, Kind)> {
        let before = self.models.clone();
        let mut went_loading = vec![];
        if let Some(rx) = &self.feed {
            for f in rx.try_iter() {
                match f {
                    Feed::Up => (self.source, self.list_now) = (Source::Events, true),
                    Feed::Event(Event::Reload) => self.list_now = true,
                    Feed::Event(e) => {
                        if let Event::Status { model, status, .. } = &e
                            && status == "loading"
                        {
                            went_loading.push(model.clone());
                        }
                        apply(&mut self.models, &e, now)
                    }
                    Feed::Down(_) => self.source = Source::Reconnecting,
                    Feed::Unsupported => self.source = Source::Polling,
                }
            }
            if self.source == Source::Polling {
                self.feed = None;
            }
        }
        let due = self.source != Source::Events
            || self.list_now
            || self.listed.is_none_or(|t| now.saturating_duration_since(t) >= LIST_EVERY);
        if due && let Some(list) = api.models() {
            self.models = merge(&self.models, list, now);
            (self.listed, self.list_now) = (Some(now), false);
        }
        // each loaded model's counters, now and then: activity when they move
        for m in self.models.iter_mut() {
            if m.state != "loaded" {
                (m.prom, m.prom_at, m.slots) = (BTreeMap::new(), None, vec![]);
                continue;
            }
            let Some(every) = self.metrics_every else { continue };
            if m.prom_at.is_none_or(|t| now.saturating_duration_since(t) >= every)
                && let Some(prom) = api.metrics(&m.id)
            {
                if active(&m.prom, &prom) {
                    m.last_active = Some(now);
                }
                (m.prom, m.prom_at) = (prom, Some(now));
            }
        }
        for (id, at) in lock(&self.shared.log_activity).iter() {
            if let Some(m) = self.models.iter_mut().find(|m| m.id == *id) {
                m.last_active = m.last_active.max(Some(*at));
            }
        }
        let watched = lock(&self.shared.watched).clone();
        for m in self.models.iter_mut().filter(|m| m.state == "loaded") {
            if watched.as_ref() == Some(&m.id) {
                m.slots = api.slots(&m.id, m.port).unwrap_or_default();
            } else {
                m.slots.clear();
            }
        }
        if self.local && self.pid != 0 && self.procs_at.is_none_or(|t| now.saturating_duration_since(t) >= PROCS_EVERY)
        {
            self.procs_at = Some(now);
            let kids = descendants(&process_table(), self.pid);
            let ports = listeners(&kids);
            for m in self.models.iter_mut() {
                m.pid = m.port.filter(|_| loaded(&m.state)).and_then(|p| ports.get(&p).copied());
                m.ram = m.pid.and_then(process_ram);
            }
        }
        for m in self.models.iter_mut() {
            m.vram = m.pid.and_then(|p| vram.get(&p).copied().flatten());
        }
        // who asked for which unload: the user here, or the rules
        let mut asked_now = {
            let mut shared = lock(&self.shared.asked);
            shared.retain(|_, t| now.saturating_duration_since(*t) < ASKED);
            shared.clone()
        };
        asked_now.extend(self.asked.iter().map(|(k, v)| (k.clone(), *v)));
        asked_now.retain(|_, t| now.saturating_duration_since(*t) < ASKED);
        let rules = lock(&self.shared.rules).clone();
        // pinned since the last tick: a newer word than an unload before it (the user's, a ttl's),
        // so the hold ends and the pin loads it; a pin there from the start leaves holds alone
        let pinned_now: Vec<String> = match (&self.last_rules, &rules) {
            (Some(before), Some(after)) => after
                .iter()
                .filter(|(id, r)| r.pin && !before.get(*id).is_some_and(|b| b.pin))
                .map(|(id, _)| id.clone())
                .collect(),
            _ => vec![],
        };
        self.last_rules = rules.clone();
        for id in &pinned_now {
            asked_now.remove(id);
            self.asked.remove(id);
            lock(&self.shared.asked).remove(id);
            self.memo.release(id);
            if self.local && self.pid != 0 {
                crate::server::set_hold(self.pid, id, false);
            }
        }
        // unloaded on purpose through another process (`corral unload`, another Corral): the hold file
        let held = if self.local && self.pid != 0 { crate::server::holds(self.pid) } else { BTreeMap::new() };
        let wall = unix_now();
        for (id, at) in &held {
            let recent = wall.saturating_sub(*at) < ASKED.as_secs();
            let loaded_again = self.models.iter().any(|m| m.id == *id && loaded(&m.state));
            if loaded_again && !recent {
                // loaded again since (by hand, or a client's request): the hold is over
                if rules.is_some() {
                    crate::server::set_hold(self.pid, id, false);
                }
                continue;
            }
            self.memo.hold(id);
            if recent {
                asked_now.entry(id.clone()).or_insert(now);
            }
        }
        for id in asked_now.keys() {
            self.memo.hold(id); // from the user, or a ttl: the pin doesn't fight it
        }
        let asked: HashSet<String> = asked_now.keys().cloned().collect();
        let mut out = changes(&before, &self.models, &asked, &went_loading);
        if let Some(rules) = rules {
            for d in policy::decide(now, &self.models, &rules, &mut self.memo) {
                match d.action {
                    Action::Load => {
                        api.act(&d.id, true);
                        out.push((d.id, Kind::PinReloaded));
                    }
                    Action::Unload => {
                        api.act(&d.id, false);
                        self.asked.insert(d.id.clone(), now);
                        out.push((d.id, Kind::TtlUnloaded { idle_min: d.idle_min.unwrap_or(0) }));
                    }
                    Action::GiveUp => out.push((d.id, Kind::PinGaveUp)),
                }
            }
        }
        self.asked.retain(|_, t| now.saturating_duration_since(*t) < ASKED);
        out.extend(api.failures().into_iter().map(|(id, error)| (id, Kind::RuleFailed { error })));
        out
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.feeding.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn st(id: &str, state: &str) -> Status {
        Status { id: id.into(), state: state.into(), ..Status::default() }
    }

    #[derive(Default)]
    struct Fake {
        list: RefCell<Vec<Status>>,
        prom: RefCell<BTreeMap<String, BTreeMap<String, f64>>>,
        asked_metrics: RefCell<Vec<String>>,
        asked_slots: RefCell<Vec<(String, Option<u16>)>>,
        acts: RefCell<Vec<(String, bool)>>,
        fail: RefCell<Vec<(String, String)>>,
    }

    impl Api for Fake {
        fn models(&self) -> Option<Vec<Status>> {
            Some(self.list.borrow().clone())
        }
        fn metrics(&self, id: &str) -> Option<BTreeMap<String, f64>> {
            self.asked_metrics.borrow_mut().push(id.into());
            self.prom.borrow().get(id).cloned()
        }
        fn slots(&self, id: &str, port: Option<u16>) -> Option<Vec<Slot>> {
            self.asked_slots.borrow_mut().push((id.into(), port));
            Some(vec![Slot { id: 0, n_ctx: 4096, used: 100, decoded: 3, busy: true }])
        }
        fn act(&self, id: &str, load: bool) {
            self.acts.borrow_mut().push((id.into(), load));
        }
        fn failures(&self) -> Vec<(String, String)> {
            self.fail.borrow_mut().drain(..).collect()
        }
    }

    #[test]
    fn events_move_the_models_states() {
        let t0 = Instant::now();
        let mut models = vec![st("a", "loaded")];
        let ev = |model: &str, status: &str, progress: Option<f64>, exit: Option<i64>| Event::Status {
            model: model.into(),
            status: status.into(),
            progress,
            exit,
            memory: None,
        };
        apply(&mut models, &ev("b", "loading", Some(0.3), None), t0);
        assert_eq!((models[1].state.as_str(), models[1].progress), ("loading", Some(0.3)), "a new model");
        let mem = router::parse_usage(
            &serde_json::json!({"n_ctx": 2048, "devices": [{"kind": "device", "name": "CUDA0", "model": 1000}]}),
        );
        let loaded =
            Event::Status { model: "b".into(), status: "loaded".into(), progress: None, exit: None, memory: mem };
        apply(&mut models, &loaded, t0);
        assert_eq!((models[1].progress, models[1].loaded_at), (None, Some(t0)));
        assert_eq!(models[1].memory.as_ref().and_then(|m| m.effective.as_ref()).map(|u| u.bytes()), Some(1000));
        apply(&mut models, &ev("a", "unloaded", None, Some(0)), t0);
        assert_eq!((models[0].failed, models[0].exit, models[0].loaded_at), (false, Some(0), None));
        apply(&mut models, &ev("b", "unloaded", None, Some(1)), t0);
        assert!(models[1].failed && models[1].memory.as_ref().unwrap().effective.is_none());
        apply(&mut models, &ev("b", "loading", None, None), t0);
        assert!(!models[1].failed, "a new try");
        apply(&mut models, &Event::Download { model: "c".into(), progress: Some(0.5) }, t0);
        assert_eq!(models[2].state, "downloading");
        apply(&mut models, &Event::Removed { model: "c".into() }, t0);
        apply(&mut models, &Event::Reload, t0);
        assert_eq!(models.len(), 2);
        let measured = Memory { status: "measured".into(), ..Memory::default() };
        apply(&mut models, &Event::Memory { model: "a".into(), memory: measured }, t0);
        assert_eq!(models[0].memory.as_ref().map(|m| m.status.as_str()), Some("measured"));
    }

    #[test]
    fn a_fresh_list_keeps_what_corral_learnt() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let before = vec![
            Status { last_active: Some(t0), loaded_at: Some(t0), pid: Some(7), ram: Some(9), ..st("a", "loaded") },
            Status { progress: Some(0.4), ..st("b", "loading") },
            Status { pid: Some(8), ..st("c", "loaded") },
        ];
        let after =
            merge(&before, vec![st("a", "loaded"), st("b", "loading"), st("c", "unloaded"), st("d", "loaded")], t1);
        assert_eq!(
            (after[0].last_active, after[0].loaded_at, after[0].pid, after[0].ram),
            (Some(t0), Some(t0), Some(7), Some(9))
        );
        assert_eq!(after[1].progress, Some(0.4));
        assert_eq!((after[2].pid, after[2].loaded_at), (None, None), "unloaded: its process is gone");
        assert_eq!((after[3].loaded_at, after[3].seen_at), (None, Some(t1)), "loaded already when first seen");
        let again = merge(&after, vec![st("c", "loaded")], t1 + Duration::from_secs(1));
        assert_eq!(again[0].loaded_at, Some(t1 + Duration::from_secs(1)), "seen loading: since when is known");
    }

    #[test]
    fn evictions_failures_and_crashes() {
        let none = HashSet::new();
        // a loads, b goes to make room
        let before = [st("a", "unloaded"), st("b", "loaded")];
        let after = [st("a", "loading"), Status { exit: Some(0), ..st("b", "unloaded") }];
        assert_eq!(changes(&before, &after, &none, &[]), [("b".to_string(), Kind::Evicted { by: "a".into() })]);
        assert!(changes(&before, &after, &HashSet::from(["b".to_string()]), &[]).is_empty(), "unloaded on purpose");
        // alone: an unload nobody here asked for, not an eviction
        assert!(changes(&[st("b", "loaded")], &[st("b", "unloaded")], &none, &[]).is_empty());
        // c took the room and failed at once: only the events saw it loading
        let failed_c = Status { failed: true, exit: Some(1), ..st("c", "unloaded") };
        let before = [st("b", "loaded"), st("c", "unloaded")];
        let after = [Status { exit: Some(0), ..st("b", "unloaded") }, failed_c];
        let out = changes(&before, &after, &none, &["c".to_string()]);
        assert_eq!(
            out,
            [("b".to_string(), Kind::Evicted { by: "c".into() }), ("c".into(), Kind::LoadFailed { code: Some(1) })]
        );
        // a load that failed, seen through the events (loading) or a poll (failed appears)
        let failed = Status { failed: true, exit: Some(1), ..st("c", "unloaded") };
        assert_eq!(
            changes(&[st("c", "loading")], std::slice::from_ref(&failed), &none, &[]),
            [("c".into(), Kind::LoadFailed { code: Some(1) })]
        );
        assert_eq!(changes(&[st("c", "unloaded")], std::slice::from_ref(&failed), &none, &[]).len(), 1);
        assert!(
            changes(std::slice::from_ref(&failed), std::slice::from_ref(&failed), &none, &[]).is_empty(),
            "told once"
        );
        assert!(changes(&[], &[failed], &none, &[]).is_empty(), "already failed before Corral looked");
        // a loaded model that died
        let died = Status { failed: true, exit: Some(139), ..st("d", "unloaded") };
        assert_eq!(
            changes(&[st("d", "loaded")], &[died], &none, &[]),
            [("d".into(), Kind::Crashed { code: 139, error: String::new() })]
        );
    }

    #[test]
    fn counters_that_move_are_activity() {
        let p = |n: f64, busy: f64| {
            BTreeMap::from([("tokens_predicted_total".to_string(), n), ("requests_processing".to_string(), busy)])
        };
        assert!(!active(&p(10.0, 0.0), &p(10.0, 0.0)));
        assert!(active(&p(10.0, 0.0), &p(12.0, 0.0)));
        assert!(active(&p(10.0, 0.0), &p(10.0, 1.0)));
        assert!(!active(&BTreeMap::new(), &p(10.0, 0.0)), "the first reading is no news");
    }

    #[test]
    fn a_tick_reads_lists_watches_and_applies_the_rules() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let api = Fake::default();
        *api.list.borrow_mut() = vec![Status { port: Some(4001), ..st("a", "loaded") }, st("b", "unloaded")];
        api.prom.borrow_mut().insert("a".into(), BTreeMap::from([("tokens_predicted_total".to_string(), 5.0)]));
        let shared = Arc::new(Shared::default());
        let mut s = Supervisor::new("http://x", "", 0, false, shared.clone(), false);
        assert_eq!(s.source, Source::Polling);
        assert!(s.tick(at(0), &api, &BTreeMap::new()).is_empty());
        assert_eq!(s.models[0].prom.get("tokens_predicted_total"), Some(&5.0));
        assert_eq!(s.models[0].last_active, None, "the first reading");
        s.tick(at(1), &api, &BTreeMap::new());
        assert_eq!(api.asked_metrics.borrow().len(), 1, "metrics every 5 s, not every second");
        api.prom.borrow_mut().insert("a".into(), BTreeMap::from([("tokens_predicted_total".to_string(), 9.0)]));
        s.tick(at(5), &api, &BTreeMap::new());
        assert_eq!(s.models[0].last_active, Some(at(5)));
        // the log saw a later request
        lock(&shared.log_activity).insert("a".into(), at(6));
        s.tick(at(7), &api, &BTreeMap::new());
        assert_eq!(s.models[0].last_active, Some(at(6)));
        // a watched model's slots, on its own port
        *lock(&shared.watched) = Some("a".into());
        s.tick(at(8), &api, &BTreeMap::new());
        assert_eq!(s.models[0].slots.len(), 1);
        assert_eq!(api.asked_slots.borrow().last(), Some(&("a".to_string(), Some(4001))));
        assert!(api.asked_slots.borrow().iter().all(|(id, _)| id == "a"), "never an unloaded model");
        *lock(&shared.watched) = None;
        s.tick(at(9), &api, &BTreeMap::new());
        assert!(s.models[0].slots.is_empty());
        // rules: b pinned, a unloaded after 1 minute idle
        *lock(&shared.rules) = Some(BTreeMap::from([
            ("b".to_string(), Rule { pin: true, ttl_min: None }),
            ("a".to_string(), Rule { pin: false, ttl_min: Some(1) }),
        ]));
        let out = s.tick(at(10), &api, &BTreeMap::new());
        assert_eq!(out, [("b".to_string(), Kind::PinReloaded)]);
        assert_eq!(api.acts.borrow()[..], [("b".to_string(), true)]);
        let out = s.tick(at(70), &api, &BTreeMap::new());
        assert!(out.contains(&("a".to_string(), Kind::TtlUnloaded { idle_min: 1 })), "{out:?}");
        // the router unloads a as asked: no eviction alert, and the failure of an action is told
        *api.list.borrow_mut() = vec![st("a", "unloaded"), st("b", "loading")];
        api.fail.borrow_mut().push(("b".into(), "HTTP 500".into()));
        let out = s.tick(at(71), &api, &BTreeMap::new());
        assert_eq!(out, [("b".to_string(), Kind::RuleFailed { error: "HTTP 500".into() })]);
    }

    /// Against a real router (CORRAL_REAL_ROUTER=http://127.0.0.1:PORT, started with
    /// --models-max 1, model "a" loaded, "b" loadable, "c" with a preset that can't load):
    /// `cargo test real_router -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_router_events_evictions_and_failures() {
        let Ok(base) = std::env::var("CORRAL_REAL_ROUTER") else { return };
        let api = Http::new(&base, "", true);
        let shared = Arc::new(Shared::default());
        let mut s = Supervisor::new(&base, "", 0, true, shared, true);
        let mut alerts = vec![];
        let mut sources = HashSet::new();
        let t0 = Instant::now();
        let mut step = 0;
        while t0.elapsed() < Duration::from_secs(25) {
            let out = s.tick(Instant::now(), &api, &BTreeMap::new());
            for a in &out {
                eprintln!("{:>5.1}s {a:?}", t0.elapsed().as_secs_f64());
            }
            alerts.extend(out);
            sources.insert(format!("{:?}", s.source));
            let secs = t0.elapsed().as_secs();
            if step == 0 && secs >= 3 {
                api.act("b", true); // evicts a (models-max 1)
                step = 1;
            } else if step == 1 && secs >= 10 {
                api.act("c", true); // fails
                step = 2;
            }
            thread::sleep(Duration::from_millis(500));
        }
        eprintln!("sources {sources:?}; models {:?}", s.models.iter().map(|m| (&m.id, &m.state)).collect::<Vec<_>>());
        assert!(sources.contains("Events"), "{sources:?}");
        assert!(alerts.contains(&("a".to_string(), Kind::Evicted { by: "b".into() })), "{alerts:?}");
        assert!(alerts.iter().any(|(id, k)| id == "c" && matches!(k, Kind::LoadFailed { .. })), "{alerts:?}");
        assert!(alerts.contains(&("b".to_string(), Kind::Evicted { by: "c".into() })), "{alerts:?}");
    }

    #[test]
    fn a_user_unload_is_not_an_eviction_and_the_pin_waits() {
        let t0 = Instant::now();
        let api = Fake::default();
        *api.list.borrow_mut() = vec![st("a", "loaded"), st("b", "unloaded")];
        let shared = Arc::new(Shared::default());
        *lock(&shared.rules) = Some(BTreeMap::from([("a".to_string(), Rule { pin: true, ttl_min: None })]));
        let mut s = Supervisor::new("http://x", "", 0, false, shared.clone(), false);
        s.tick(t0, &api, &BTreeMap::new());
        lock(&shared.asked).insert("a".into(), t0);
        *api.list.borrow_mut() = vec![st("a", "unloaded"), st("b", "loading")];
        assert!(s.tick(t0 + Duration::from_secs(1), &api, &BTreeMap::new()).is_empty());
        assert!(s.tick(t0 + Duration::from_secs(200), &api, &BTreeMap::new()).is_empty(), "held until loaded again");
        assert!(api.acts.borrow().is_empty());
    }

    /// `corral unload <profile> a` (another process) on a pinned model: the hold file tells the
    /// Corral in charge, which leaves it unloaded and doesn't call it an eviction; once it is loaded
    /// again (a client asked for it) the pin is back.
    #[test]
    fn an_unload_from_another_process_is_held() {
        let pid = 4_000_000_011; // the router's: only its run files matter here
        let fake = Fake::default();
        *fake.list.borrow_mut() = vec![st("a", "loaded"), st("b", "loading")];
        let shared = Arc::new(Shared::default());
        *lock(&shared.rules) = Some(BTreeMap::from([("a".to_string(), Rule { pin: true, ttl_min: None })]));
        let mut s = Supervisor::new("http://x", "", pid, true, shared, false);
        let t0 = Instant::now();
        s.tick(t0, &fake, &BTreeMap::new());
        crate::server::set_hold(pid, "a", true); // what `corral unload` writes before asking
        *fake.list.borrow_mut() = vec![st("a", "unloaded"), st("b", "loading")];
        let alerts = s.tick(t0 + Duration::from_secs(1), &fake, &BTreeMap::new());
        assert!(fake.acts.borrow().is_empty(), "loaded again: {:?}", fake.acts.borrow());
        assert!(!alerts.iter().any(|(_, k)| matches!(k, Kind::Evicted { .. })), "{alerts:?}");
        s.tick(t0 + Duration::from_secs(120), &fake, &BTreeMap::new());
        assert!(fake.acts.borrow().is_empty(), "held until loaded again");
        // without a hold the same unload is the router's doing: the pin brings it back
        let other = Fake::default();
        *other.list.borrow_mut() = vec![st("a", "loaded")];
        let shared = Arc::new(Shared::default());
        *lock(&shared.rules) = Some(BTreeMap::from([("a".to_string(), Rule { pin: true, ttl_min: None })]));
        let mut free = Supervisor::new("http://x", "", 4_000_000_012, true, shared, false);
        free.tick(t0, &other, &BTreeMap::new());
        *other.list.borrow_mut() = vec![st("a", "unloaded")];
        free.tick(t0 + Duration::from_secs(1), &other, &BTreeMap::new());
        assert_eq!(other.acts.borrow()[..], [("a".to_string(), true)]);
        // loaded again by a client's request: the hold, older than a minute, ends
        crate::server::set_hold(pid, "a", true);
        let mut old = crate::server::holds(pid);
        old.insert("a".into(), unix_now() - 3600);
        std::fs::write(crate::server::run_dir().join(format!("{pid}.hold")), serde_json::to_string(&old).unwrap())
            .unwrap();
        *fake.list.borrow_mut() = vec![st("a", "loaded")];
        s.tick(t0 + Duration::from_secs(200), &fake, &BTreeMap::new());
        assert!(crate::server::holds(pid).is_empty(), "the hold is over");
    }

    /// A model unloaded by the user (or its ttl) and then pinned: the pin is the newer word, so the
    /// hold ends and the model is loaded. A pin there from the start leaves the hold alone.
    #[test]
    fn pinning_a_held_model_loads_it() {
        let pid = 4_000_000_013;
        let fake = Fake::default();
        *fake.list.borrow_mut() = vec![st("a", "loaded")];
        let shared = Arc::new(Shared::default());
        *lock(&shared.rules) = Some(BTreeMap::new());
        let mut s = Supervisor::new("http://x", "", pid, true, shared.clone(), false);
        let t0 = Instant::now();
        s.tick(t0, &fake, &BTreeMap::new());
        crate::server::set_hold(pid, "a", true);
        lock(&shared.asked).insert("a".into(), t0);
        *fake.list.borrow_mut() = vec![st("a", "unloaded")];
        s.tick(t0 + Duration::from_secs(1), &fake, &BTreeMap::new());
        let pin = BTreeMap::from([("a".to_string(), Rule { pin: true, ttl_min: None })]);
        *lock(&shared.rules) = Some(pin.clone());
        s.tick(t0 + Duration::from_secs(2), &fake, &BTreeMap::new());
        assert_eq!(fake.acts.borrow()[..], [("a".to_string(), true)], "pinned: loaded");
        assert!(crate::server::holds(pid).is_empty(), "the hold is over");
        // pinned before this Corral looked: the user's unload stands
        crate::server::set_hold(pid, "a", true);
        let other = Fake::default();
        *other.list.borrow_mut() = vec![st("a", "unloaded")];
        let shared = Arc::new(Shared::default());
        *lock(&shared.rules) = Some(pin);
        let mut s = Supervisor::new("http://x", "", pid, true, shared, false);
        s.tick(t0, &other, &BTreeMap::new());
        s.tick(t0 + Duration::from_secs(5), &other, &BTreeMap::new());
        assert!(other.acts.borrow().is_empty(), "{:?}", other.acts.borrow());
        crate::server::set_hold(pid, "a", false);
    }

    /// A router with --sleep-idle-seconds: its models' /metrics, which may count as activity, are
    /// asked less often than that (the supervisor) or not at all (a one-shot probe, `corral top`).
    #[test]
    fn metrics_dont_keep_a_sleepy_router_s_models_awake() {
        let words = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert_eq!(metrics_every(&words("srv --port 1"), false), Some(METRICS_EVERY));
        assert_eq!(metrics_every(&words("srv --port 1"), true), Some(METRICS_EVERY));
        assert_eq!(metrics_every(&words("srv --sleep-idle-seconds 60"), false), Some(Duration::from_secs(91)));
        assert_eq!(metrics_every(&words("srv --sleep-idle-seconds 60"), true), None);
        assert_eq!(metrics_every(&words("srv --sleep-idle-seconds -1"), true), Some(METRICS_EVERY), "off");
        assert_eq!(metrics_every(&[], true), Some(METRICS_EVERY), "an old run file: not known");
        let fake = Fake::default();
        *fake.list.borrow_mut() = vec![st("a", "loaded")];
        fake.prom.borrow_mut().insert("a".into(), BTreeMap::from([("tokens_predicted_total".to_string(), 1.0)]));
        let t0 = Instant::now();
        let mut probe = Supervisor::new("http://x", "", 0, false, Arc::default(), false);
        probe.metrics_every = metrics_every(&words("srv --sleep-idle-seconds 60"), true);
        probe.tick(t0, &fake, &BTreeMap::new());
        assert!(fake.asked_metrics.borrow().is_empty(), "a probe asks none");
        let mut s = Supervisor::new("http://x", "", 0, false, Arc::default(), false);
        s.metrics_every = metrics_every(&words("srv --sleep-idle-seconds 60"), false);
        for secs in [0, 10, 59, 61] {
            s.tick(t0 + Duration::from_secs(secs), &fake, &BTreeMap::new());
        }
        assert_eq!(fake.asked_metrics.borrow().len(), 1, "once: the model may fall asleep in between");
        s.tick(t0 + Duration::from_secs(92), &fake, &BTreeMap::new());
        assert_eq!(fake.asked_metrics.borrow().len(), 2);
    }
}
