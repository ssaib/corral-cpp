//! What a llama-server is doing, read from its log and its API: the startup steps, the slots,
//! the speeds, the requests, the log lines. Logic only: `tui::dashboard` draws it, and `corral
//! start` from the terminal uses it with no screen at all.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::common::*;
use crate::fleet::alerts::{self, Kind, QueueWatch};
use crate::lang::{Text, pick};
use crate::server::Metrics;

const KEEP_LINES: usize = 3000;

static RE_LINE: LazyLock<Regex> = re!(r"^[\d.]+ ([IWEDT]) (\S+)\s+(.*)$");
static RE_SLOTS: LazyLock<Regex> = re!(r"n_slots = (\d+), n_ctx_slot = (\d+)");
static RE_LAUNCH: LazyLock<Regex> = re!(r"launch_slot_: id\s+(\d+) \| task (\d+)");
static RE_RELEASE: LazyLock<Regex> = re!(r"release: id\s+(\d+) .*n_tokens = (\d+)");
// the time spent too: summed, it gives the average speed over any span (see `Window`)
static RE_PROMPT: LazyLock<Regex> =
    re!(r"prompt eval time =\s+([\d.]+) ms /\s+(\d+) tokens.*?([\d.]+) tokens per second");
static RE_EVAL: LazyLock<Regex> = re!(r"\|\s+eval time =\s+([\d.]+) ms /\s+(\d+) tokens.*?([\d.]+) tokens per second");
static RE_LISTEN: LazyLock<Regex> = re!(r"listening on (\S+)");
// router mode: which model each child port is, and a child's own line forwarded as "[port] line"
static RE_SPAWN: LazyLock<Regex> = re!(r"spawning server instance with name=(\S+) on port (\d+)");
static RE_CHILD: LazyLock<Regex> = re!(r"^\[\s*(\d+)\] (.*)$");
// startup steps: (label, any of these marks it done); a later match implies the earlier ones
pub(crate) const STEPS: [(Text, &[&str]); 5] = [
    (["process start", "avvio processo"], &["loading model"]),
    (["model weights", "pesi modello"], &["loaded multimodal", "n_slots ="]),
    (["vision projector", "proiettore vision"], &["loaded multimodal"]),
    (["slots / context", "slot / contesto"], &["n_slots ="]),
    (["HTTP server", "server HTTP"], &["listening on"]),
];

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Info {
    pub alias: String,
    pub model: String,
    pub mmproj: String,
    pub endpoint: String,
    pub install: String,
    pub backend: String,
    pub version: String,
    /// (name, value) pairs shown in the sidebar
    pub settings: Vec<(String, String)>,
    /// a multi-model router (its screen is `tui::router::RouterLive`)
    #[serde(default)]
    pub router: bool,
    /// the computer it runs on, as ssh names it ("" = this one)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
}

impl Info {
    /// The preset it runs ("" = not known), from its settings (see `server::name_preset`).
    pub fn preset(&self) -> &str {
        self.settings.iter().find(|(k, _)| k == "preset").map_or("", |(_, v)| v.as_str())
    }
}

/// A line of the server's log as read; how it looks is the screens' business.
pub struct LogLine {
    pub level: char,   // I, W, E, D or T
    pub clock: String, // when Corral read it
    pub actor: String, // srv, slot, load…, or a router's model id; at most 11 characters
    pub msg: String,
    pub(crate) text: String, // lowercase "actor message", for the text filter
}

/// Running totals of what a server, or one model of a router, did: read from its log, so they
/// cost no request and wake no model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Counters {
    pub requests: u64,
    pub prompt_tokens: u64,
    /// milliseconds spent reading prompts / generating
    pub prompt_ms: f64,
    pub gen_tokens: u64,
    pub gen_ms: f64,
    pub errors: u64,
}

impl Counters {
    /// What was added since `before`.
    pub fn minus(&self, before: &Counters) -> Counters {
        Counters {
            requests: self.requests.saturating_sub(before.requests),
            prompt_tokens: self.prompt_tokens.saturating_sub(before.prompt_tokens),
            prompt_ms: (self.prompt_ms - before.prompt_ms).max(0.0),
            gen_tokens: self.gen_tokens.saturating_sub(before.gen_tokens),
            gen_ms: (self.gen_ms - before.gen_ms).max(0.0),
            errors: self.errors.saturating_sub(before.errors),
        }
    }
}

/// The average speeds over the last `Window::SPAN`: the totals at each change, and the speed is
/// tokens over the time spent on them since the last change before the span began.
#[derive(Clone, Debug, Default)]
pub struct Window {
    seen: VecDeque<(Instant, Counters)>,
}

impl Window {
    pub const SPAN: Duration = Duration::from_secs(300);

    pub fn add(&mut self, now: Instant, c: &Counters) {
        self.seen.push_back((now, c.clone()));
        // one sample from before the span stays: it is where the span's counting starts
        while self.seen.len() > 1 && self.seen[1].0 + Self::SPAN <= now {
            self.seen.pop_front();
        }
        if self.seen.len() > 600 {
            self.seen.remove(1); // a very busy server: coarser, never longer
        }
    }

    /// (prompt, generation) tokens per second over the span before `now`; None: no work in it.
    pub fn rates(&self, now: Instant) -> (Option<f64>, Option<f64>) {
        let Some((last_at, last)) = self.seen.back() else { return (None, None) };
        if *last_at + Self::SPAN <= now {
            return (None, None);
        }
        // nothing from before the span: the totals started from zero within it
        let zero = Counters::default();
        let base = self.seen.iter().rev().find(|(t, _)| *t + Self::SPAN <= now).map_or(&zero, |(_, c)| c);
        let d = last.minus(base);
        let rate = |tokens: u64, ms: f64| (ms > 0.0 && tokens > 0).then(|| tokens as f64 * 1000.0 / ms);
        (rate(d.prompt_tokens, d.prompt_ms), rate(d.gen_tokens, d.gen_ms))
    }
}

/// What the log says about one model (a single server's, or each model of a router's).
#[derive(Clone, Debug, Default)]
pub struct ModelLog {
    pub totals: Counters,
    pub warns: u64,
    /// the last request line
    pub last_active: Option<Instant>,
    pub n_slots: usize,
    pub n_ctx: u64,
    /// slots processing a task now
    pub busy: BTreeSet<usize>,
    pub last_pp: f64,
    pub last_tg: f64,
    pub window: Window,
    last_oom: Option<Instant>,
}

impl ModelLog {
    /// A sign of a request at `now`; not from a log read back after an adoption (`replaying`): those
    /// requests are old, and the model would look busy just now (idle 0, a ttl started again).
    fn active(&mut self, now: Instant, replaying: bool) {
        if !replaying {
            self.last_active = Some(now);
        }
    }

    /// The totals changed: a point of the speeds' window. While replaying only the last one stays,
    /// dated before the span: the base the next real requests are measured from.
    fn counted(&mut self, now: Instant, replaying: bool) {
        if replaying {
            let before = now.checked_sub(Window::SPAN + Duration::from_secs(1)).unwrap_or(now);
            self.window.seen = VecDeque::from([(before, self.totals.clone())]);
        } else {
            self.window.add(now, &self.totals);
        }
    }
}

/// How things are going, for the colour the screens give the status.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Info,
    Good,
    Warning,
    Bad,
}

pub struct Dashboard {
    pub(crate) info: Info,
    pub(crate) log_path: PathBuf,
    pub(crate) t0: Instant,
    pub(crate) end: Option<Instant>,
    pub(crate) lines: VecDeque<LogLine>,
    pub(crate) done: usize, // startup steps completed
    pub(crate) status: String,
    pub(crate) status_tone: Tone,
    pub(crate) url: Option<String>,
    pub(crate) exit_code: Option<i32>,
    pub(crate) lost: bool, // a server on another computer: the link dropped (it may still run there)
    pub(crate) n_slots: usize,
    pub(crate) n_ctx: u64,
    pub(crate) busy: BTreeMap<usize, (u64, Instant)>,
    pub(crate) requests: u64,
    pub(crate) tok_prompt: u64,
    pub(crate) tok_gen: u64,
    pub(crate) warns: u64,
    pub(crate) errors: u64,
    pub(crate) last_pp: f64,
    pub(crate) last_tg: f64,
    pub(crate) tg_hist: VecDeque<f64>,
    pub(crate) scroll: usize, // shown log lines scrolled back from the end
    pub(crate) paused: bool,  // the view stays put while lines arrive
    pub(crate) only_warn: bool,
    pub(crate) search: String, // lowercase; "" = no text filter
    pub(crate) m: Metrics,
    pub(crate) live: VecDeque<f64>,               // generated tok/s between polls
    pub(crate) generated: Option<(f64, Instant)>, // tokens generated so far (finished + running) at the last poll
    /// router: generated tok/s of each loaded model between polls, and its counter at the last poll
    pub(crate) model_tps: BTreeMap<String, f64>,
    pub(crate) model_gen: BTreeMap<String, (f64, Instant)>,
    pub(crate) children: BTreeMap<String, String>, // router: child port -> model id
    /// what the log says of the server itself, and (router) of each model by id
    pub(crate) own: ModelLog,
    pub(crate) per_model: BTreeMap<String, ModelLog>,
    /// requests waiting for a slot, by router model id ("" = the server itself)
    pub(crate) queues: BTreeMap<String, QueueWatch>,
    /// alerts noticed in the log and the metrics, for `Server::pump`: (router model id or "", what)
    pub(crate) alerts: Vec<(String, Kind)>,
    /// lines replayed from an existing log (an adopted server): no alerts from them
    pub(crate) replaying: bool,
}

impl Dashboard {
    pub fn new(info: Info, log_path: PathBuf) -> Self {
        Self {
            info,
            log_path,
            t0: Instant::now(),
            end: None,
            lines: VecDeque::new(),
            done: 0,
            status: tr!("starting…", "avvio…").into(),
            status_tone: Tone::Info,
            url: None,
            exit_code: None,
            lost: false,
            n_slots: 0,
            n_ctx: 0,
            busy: BTreeMap::new(),
            requests: 0,
            tok_prompt: 0,
            tok_gen: 0,
            warns: 0,
            errors: 0,
            last_pp: 0.0,
            last_tg: 0.0,
            tg_hist: VecDeque::new(),
            scroll: 0,
            paused: false,
            only_warn: false,
            search: String::new(),
            m: Metrics::default(),
            live: VecDeque::new(),
            generated: None,
            model_tps: BTreeMap::new(),
            model_gen: BTreeMap::new(),
            children: BTreeMap::new(),
            own: ModelLog::default(),
            per_model: BTreeMap::new(),
            queues: BTreeMap::new(),
            alerts: vec![],
            replaying: false,
        }
    }

    /// What the log says of router model `id` (None: a single server, or no line of it yet).
    pub fn model_log(&self, id: &str) -> Option<&ModelLog> {
        self.per_model.get(id)
    }

    /// What the log says of the server itself.
    pub fn own_log(&self) -> &ModelLog {
        &self.own
    }

    /// Alerts noticed since the last call.
    pub fn take_alerts(&mut self) -> Vec<(String, Kind)> {
        std::mem::take(&mut self.alerts)
    }

    // -- state ---------------------------------------------------------------

    pub fn finished(&mut self, code: Option<i32>) {
        self.exit_code = Some(code.unwrap_or(-1));
        self.end = Some(Instant::now());
        self.status =
            code.map_or(tr!("ended", "terminato").into(), |c| trf!("ended · code {c}", "terminato · codice {c}"));
        self.status_tone = if code.is_none_or(|c| c == 0) { Tone::Good } else { Tone::Bad };
    }

    /// The link to a server on another computer dropped, `why` (ssh's last words, or "").
    pub fn lost(&mut self, why: &str) {
        self.exit_code = Some(-1);
        self.end = Some(Instant::now());
        self.lost = true;
        self.status = if why.is_empty() {
            tr!("link lost", "collegamento perso").into()
        } else {
            trf!("link lost: {why}", "collegamento perso: {why}")
        };
        self.status_tone = Tone::Warning;
    }

    pub fn stopping(&mut self, n: u32) {
        let s = if n == 1 && cfg!(unix) {
            tr!("stopping… (again = kill)", "arresto… (di nuovo = kill)")
        } else {
            "kill…"
        };
        (self.status, self.status_tone) = (s.into(), Tone::Warning);
    }

    /// A poll of the server's API. Live generation speed = growth of the tokens generated so far:
    /// the /metrics counter (finished tasks) plus what the busy slots decoded (running ones).
    pub fn metrics(&mut self, m: Metrics) {
        let running: u64 = m.slots.iter().filter(|s| s.busy).map(|s| s.decoded).sum();
        let total = m.prom.get("tokens_predicted_total").copied().unwrap_or(0.0) + running as f64;
        if m.health == "ok" {
            if let Some((prev, at)) = self.generated {
                self.live.push_back((total - prev).max(0.0) / at.elapsed().as_secs_f64().max(0.2));
                if self.live.len() > 30 {
                    self.live.pop_front();
                }
            }
            self.generated = Some((total, Instant::now()));
        }
        let now = Instant::now();
        if m.health == "ok" && !self.info.router {
            let waiting = m.prom.get("requests_deferred").copied().unwrap_or(0.0);
            if let Some((waiting, secs)) = self.queues.entry(String::new()).or_default().see(now, waiting) {
                self.alerts.push((String::new(), Kind::QueueGrowing { waiting, secs }));
            }
        }
        if m.health == "ok" && self.info.router {
            for s in &m.models {
                let waiting = s.prom.get("requests_deferred").copied().unwrap_or(0.0);
                if let Some((waiting, secs)) = self.queues.entry(s.id.clone()).or_default().see(now, waiting) {
                    self.alerts.push((s.id.clone(), Kind::QueueGrowing { waiting, secs }));
                }
            }
        }
        if m.health == "ok" && self.info.router {
            // ponytail: finished requests only (a router's /metrics per model, no per-slot progress)
            // a model's /metrics is read every few polls: a rate between two readings, kept until the next
            for s in &m.models {
                let (Some(&tot), Some(at)) = (s.prom.get("tokens_predicted_total"), s.prom_at) else {
                    self.model_tps.remove(&s.id);
                    self.model_gen.remove(&s.id);
                    continue;
                };
                match self.model_gen.get(&s.id) {
                    Some(&(_, prev_at)) if prev_at == at => continue, // the same reading again
                    Some(&(prev, prev_at)) => {
                        let rate = (tot - prev).max(0.0) / at.duration_since(prev_at).as_secs_f64().max(0.2);
                        self.model_tps.insert(s.id.clone(), rate);
                    }
                    None => {}
                }
                self.model_gen.insert(s.id.clone(), (tot, at));
            }
        }
        self.m = m;
    }

    pub fn is_router(&self) -> bool {
        self.info.router
    }

    /// In a word, and how that's going.
    pub fn state(&self) -> (&'static str, Tone) {
        if self.lost {
            (tr!("disconnected", "scollegato"), Tone::Warning)
        } else if self.exit_code.is_some() {
            (tr!("ended", "terminato"), Tone::Bad)
        } else if self.url.is_some() || self.m.health == "ok" {
            (tr!("ready", "pronto"), Tone::Good)
        } else {
            (tr!("loading", "caricamento"), Tone::Warning)
        }
    }

    pub fn uptime(&self) -> u64 {
        self.end.unwrap_or_else(Instant::now).duration_since(self.t0).as_secs()
    }

    pub fn alias(&self) -> &str {
        &self.info.alias
    }

    pub fn endpoint(&self) -> &str {
        &self.info.endpoint
    }

    pub(crate) fn shown(&self, l: &LogLine) -> bool {
        (!self.only_warn || matches!(l.level, 'W' | 'E')) && (self.search.is_empty() || l.text.contains(&self.search))
    }

    // -- parsing -------------------------------------------------------------

    pub fn feed(&mut self, raw: &str) {
        let raw = raw.trim_end();
        if raw.is_empty() {
            return;
        }
        if let Some(m) = RE_SPAWN.captures(raw) {
            self.children.insert(m[2].to_string(), m[1].to_string());
        }
        // a router's child: its own line, under the model's id
        let mut known_child = None;
        let (child, raw) = match RE_CHILD.captures(raw) {
            Some(m) => {
                let port = &m[1];
                known_child = self.children.get(port).cloned();
                let id = known_child.clone().unwrap_or_else(|| port.to_string());
                (Some(id), m.get(2).map_or("", |x| x.as_str()))
            }
            None => (None, raw),
        };
        let (level, actor, msg) = match RE_LINE.captures(raw) {
            Some(m) => (m[1].to_string(), m[2].trim_end_matches(':').to_string(), m[3].to_string()),
            None => ("I".into(), "server".into(), raw.to_string()),
        };
        let (actor, msg) = match child {
            Some(id) => (id, format!("{actor} {msg}")),
            None => (actor, msg),
        };
        for (i, (_, marks)) in STEPS.iter().enumerate() {
            if i >= self.done && marks.iter().any(|k| msg.contains(k)) {
                self.done = i + 1;
                if let Some((next, _)) = STEPS.get(i + 1) {
                    self.status = trf!("loading · {}", "caricamento · {}", pick(*next));
                }
            }
        }
        let num = |s: &str| s.parse::<u64>().unwrap_or(0);
        let float = |s: &str| s.parse::<f64>().unwrap_or(0.0);
        let now = Instant::now();
        let replaying = self.replaying;
        let log = match &known_child {
            Some(id) => self.per_model.entry(id.clone()).or_default(),
            None => &mut self.own,
        };
        if let Some(m) = RE_SLOTS.captures(&msg) {
            (self.n_slots, self.n_ctx) = (num(&m[1]) as usize, num(&m[2]));
            (log.n_slots, log.n_ctx) = (self.n_slots, self.n_ctx);
        } else if let Some(m) = RE_LISTEN.captures(&msg) {
            if known_child.is_none() {
                self.url = Some(m[1].into());
                (self.status, self.status_tone) = (tr!("ready", "pronto").into(), Tone::Good);
            }
        } else if let Some(m) = RE_LAUNCH.captures(&msg) {
            self.busy.insert(num(&m[1]) as usize, (num(&m[2]), now));
            log.busy.insert(num(&m[1]) as usize);
            log.active(now, replaying);
        } else if let Some(m) = RE_RELEASE.captures(&msg) {
            self.busy.remove(&(num(&m[1]) as usize));
            log.busy.remove(&(num(&m[1]) as usize));
            log.active(now, replaying);
        } else if let Some(m) = RE_PROMPT.captures(&msg) {
            self.requests += 1;
            self.tok_prompt += num(&m[2]);
            self.last_pp = float(&m[3]);
            log.totals.requests += 1;
            log.totals.prompt_tokens += num(&m[2]);
            log.totals.prompt_ms += float(&m[1]);
            log.last_pp = float(&m[3]);
            log.active(now, replaying);
            log.counted(now, replaying);
        } else if let Some(m) = RE_EVAL.captures(&msg) {
            self.tok_gen += num(&m[2]);
            self.last_tg = float(&m[3]);
            self.tg_hist.push_back(self.last_tg);
            if self.tg_hist.len() > 24 {
                self.tg_hist.pop_front();
            }
            log.totals.gen_tokens += num(&m[2]);
            log.totals.gen_ms += float(&m[1]);
            log.last_tg = float(&m[3]);
            log.active(now, replaying);
            log.counted(now, replaying);
        } else if msg.contains("cleaning up before exit") && known_child.is_none() {
            (self.status, self.status_tone) = (tr!("stopping…", "arresto…").into(), Tone::Warning);
        }
        self.warns += u64::from(level == "W");
        self.errors += u64::from(level == "E");
        log.warns += u64::from(level == "W");
        log.totals.errors += u64::from(level == "E");
        // one alert for a burst of lines about the same failed allocation
        if !self.replaying && alerts::out_of_memory(&msg) && log.last_oom.is_none_or(|t| t.elapsed().as_secs() > 10) {
            log.last_oom = Some(now);
            self.alerts.push((known_child.clone().unwrap_or_default(), Kind::OutOfMemory { line: clip(&msg, 200) }));
        }
        let actor: String = actor.chars().take(11).collect();
        let text = format!("{actor} {msg}").to_lowercase();
        let level = level.chars().next().unwrap_or('I');
        // ponytail: the clock is when Corral read the line (a re-adopted server's history gets "now")
        let l = LogLine { level, clock: clock(), actor, msg, text };
        if (self.scroll > 0 || self.paused) && self.shown(&l) {
            self.scroll += 1; // keep the view still
        }
        self.lines.push_back(l);
        if self.lines.len() > KEEP_LINES {
            self.lines.pop_front();
        }
    }

    /// Move the log view by `d` lines (positive = back in time).
    pub fn scroll(&mut self, d: i32) {
        let n = self.lines.iter().filter(|l| self.shown(l)).count();
        self.scroll = (self.scroll as i64 + d as i64).clamp(0, n as i64) as usize;
    }

    /// Back to following the end (and out of pause).
    pub fn follow(&mut self) {
        (self.scroll, self.paused) = (0, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::Status;

    #[test]
    fn each_router_model_has_its_own_counters() {
        let mut d = Dashboard::new(Info { router: true, ..Info::default() }, PathBuf::from("x.log"));
        d.feed("0.00.346 I srv          load: spawning server instance with name=coder on port 53093");
        d.feed(
            "[53093] 0.00.405 I srv    load_model: initializing, n_slots = 4, n_ctx_slot = 2048, kv_unified = 'true'",
        );
        d.feed("[53093] 0.05.074 I slot launch_slot_: id  1 | task 7 | processing task, is_child = 0");
        d.feed(
            "[53093] 0.05.118 I slot print_timing: id  1 | task 7 | prompt eval time =      20.00 ms /    25 tokens \
             (    0.80 ms per token,  1250.00 tokens per second)",
        );
        d.feed(
            "[53093] 0.05.119 I slot print_timing: id  1 | task 7 |        eval time =     100.00 ms /     4 tokens \
             (   25.00 ms per token,    40.00 tokens per second)",
        );
        let coder = d.model_log("coder").unwrap();
        assert_eq!((coder.n_slots, coder.n_ctx, coder.busy.len()), (4, 2048, 1));
        assert_eq!(
            coder.totals,
            Counters { requests: 1, prompt_tokens: 25, prompt_ms: 20.0, gen_tokens: 4, gen_ms: 100.0, errors: 0 }
        );
        assert_eq!((coder.last_pp, coder.last_tg), (1250.0, 40.0));
        assert!(coder.last_active.is_some());
        assert_eq!(coder.window.rates(Instant::now()), (Some(1250.0), Some(40.0)));
        d.feed("[53093] 0.05.120 I slot      release: id  1 | task 7 | stop processing: n_tokens = 29, truncated = 0");
        assert!(d.model_log("coder").unwrap().busy.is_empty());
        assert_eq!(d.own_log().totals.requests, 0, "the router itself served nothing");
        assert_eq!(d.requests, 1, "the dashboard's own total still counts it");
        // a child's "listening" is not the router's
        d.feed("[53093] 0.00.418 I srv  server_on_li: listening on http://localhost:53093");
        assert_eq!(d.url, None);
        // out of memory: one alert for the burst, none while replaying an old log
        d.feed("[53093] 0.06.0 E ggml_backend_cuda_buffer_type_alloc_buffer: cudaMalloc failed: out of memory");
        d.feed("[53093] 0.06.1 E llama_model_load: failed to allocate buffer");
        let alerts = d.take_alerts();
        assert_eq!(alerts.len(), 1);
        assert!(matches!(&alerts[0], (id, Kind::OutOfMemory { .. }) if id == "coder"));
        assert_eq!(d.model_log("coder").unwrap().totals.errors, 2);
        let mut old = Dashboard::new(Info::default(), PathBuf::from("y.log"));
        old.replaying = true;
        old.feed("0.01 E srv  cudaMalloc failed: out of memory");
        assert!(old.take_alerts().is_empty());
    }

    /// An adopted server's old log: its requests count in the totals, but nobody looks busy now
    /// (idle, ttl, the planner's least recently used) and the speeds of the last five minutes
    /// start from what comes next.
    #[test]
    fn a_replayed_log_is_history_not_activity() {
        let prompt = |ms: u32, n: u32| {
            format!(
                "0.05.1 I slot print_timing: id  0 | task 7 | prompt eval time =  {ms}.00 ms /  {n} tokens \
                 (    0.80 ms per token,  1250.00 tokens per second)"
            )
        };
        let mut d = Dashboard::new(Info::default(), PathBuf::from("z.log"));
        d.replaying = true;
        d.feed("0.05.0 I slot launch_slot_: id  0 | task 7 | processing task, is_child = 0");
        d.feed(&prompt(20, 25));
        d.feed(&prompt(20, 25));
        d.feed("0.05.2 I slot      release: id  0 | task 7 | stop processing: n_tokens = 29, truncated = 0");
        let own = d.own_log();
        assert_eq!(own.totals.requests, 2, "counted");
        assert_eq!(own.last_active, None, "not a request of now");
        assert_eq!(own.window.rates(Instant::now()), (None, None), "no work in the last five minutes");
        d.replaying = false;
        d.feed(&prompt(100, 50)); // 500 tokens/s, the old ones were 1250
        let own = d.own_log();
        assert!(own.last_active.is_some());
        assert_eq!(own.window.rates(Instant::now()).0, Some(500.0), "only what came after the replay");
    }

    #[test]
    fn five_minute_averages_from_the_log() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let c = |gen_tokens: u64, gen_ms: f64| Counters { gen_tokens, gen_ms, ..Counters::default() };
        let mut w = Window::default();
        assert_eq!(w.rates(t0), (None, None));
        w.add(at(0), &Counters::default());
        w.add(at(10), &c(100, 2000.0)); // 50 t/s
        w.add(at(200), &c(300, 4000.0)); // then 100 t/s
        assert_eq!(w.rates(at(250)).1, Some(75.0), "both requests: 300 tokens in 4 s");
        assert_eq!(w.rates(at(400)).1, Some(100.0), "only the second one is in the last 5 minutes");
        assert_eq!(w.rates(at(501)), (None, None), "nothing in the last 5 minutes");
    }

    #[test]
    fn a_queue_that_doesnt_empty_is_told() {
        let mut d = Dashboard::new(Info::default(), PathBuf::from("x.log"));
        let waiting = |n: f64| Metrics {
            health: "ok".into(),
            prom: [("requests_deferred".to_string(), n)].into(),
            ..Metrics::default()
        };
        d.metrics(waiting(2.0));
        assert!(d.take_alerts().is_empty());
        // pretend it has waited long enough: the watch is fed the time by `metrics`
        let mut q = QueueWatch::default();
        q.see(Instant::now() - Duration::from_secs(40), 2.0);
        d.queues.insert(String::new(), q);
        d.metrics(waiting(2.0));
        assert!(matches!(d.take_alerts()[..], [(_, Kind::QueueGrowing { waiting: 2, .. })]));
    }

    #[test]
    fn a_router_models_rate_between_two_readings() {
        let mut d = Dashboard::new(Info { router: true, ..Info::default() }, PathBuf::from("x.log"));
        let t0 = Instant::now();
        let poll = |tot: f64, at: Instant| Metrics {
            health: "ok".into(),
            models: vec![Status {
                id: "a".into(),
                state: "loaded".into(),
                prom: [("tokens_predicted_total".to_string(), tot)].into(),
                prom_at: Some(at),
                ..Status::default()
            }],
            ..Metrics::default()
        };
        d.metrics(poll(100.0, t0));
        assert!(d.model_tps.is_empty());
        let t5 = t0 + Duration::from_secs(5);
        d.metrics(poll(600.0, t5));
        assert_eq!(d.model_tps.get("a"), Some(&100.0)); // 500 tokens in 5 s
        d.metrics(poll(600.0, t5)); // the same reading, a second later: the rate stands
        assert_eq!(d.model_tps.get("a"), Some(&100.0));
        d.metrics(Metrics {
            health: "ok".into(),
            models: vec![Status { id: "a".into(), ..Status::default() }],
            ..Metrics::default()
        });
        assert!(d.model_tps.is_empty(), "unloaded: no rate");
    }
}
