//! What a llama-server is doing, read from its log and its API: the startup steps, the slots,
//! the speeds, the requests, the log lines. Logic only: `tui::dashboard` draws it, and `corral
//! start` from the terminal uses it with no screen at all.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Instant;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::common::*;
use crate::lang::{Text, pick};
use crate::server::Metrics;

const KEEP_LINES: usize = 3000;

static RE_LINE: LazyLock<Regex> = re!(r"^[\d.]+ ([IWEDT]) (\S+)\s+(.*)$");
static RE_SLOTS: LazyLock<Regex> = re!(r"n_slots = (\d+), n_ctx_slot = (\d+)");
static RE_LAUNCH: LazyLock<Regex> = re!(r"launch_slot_: id\s+(\d+) \| task (\d+)");
static RE_RELEASE: LazyLock<Regex> = re!(r"release: id\s+(\d+) .*n_tokens = (\d+)");
static RE_PROMPT: LazyLock<Regex> =
    re!(r"prompt eval time =\s+[\d.]+ ms /\s+(\d+) tokens.*?([\d.]+) tokens per second");
static RE_EVAL: LazyLock<Regex> = re!(r"\|\s+eval time =\s+[\d.]+ ms /\s+(\d+) tokens.*?([\d.]+) tokens per second");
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

/// A line of the server's log as read; how it looks is the screens' business.
pub struct LogLine {
    pub level: char,   // I, W, E, D or T
    pub clock: String, // when Corral read it
    pub actor: String, // srv, slot, load…, or a router's model id; at most 11 characters
    pub msg: String,
    pub(crate) text: String, // lowercase "actor message", for the text filter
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
        }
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
        let (child, raw) = match RE_CHILD.captures(raw) {
            Some(m) => {
                let port = &m[1];
                let id = self.children.get(port).cloned().unwrap_or_else(|| port.to_string());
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
        if let Some(m) = RE_SLOTS.captures(&msg) {
            (self.n_slots, self.n_ctx) = (num(&m[1]) as usize, num(&m[2]));
        } else if let Some(m) = RE_LISTEN.captures(&msg) {
            self.url = Some(m[1].into());
            (self.status, self.status_tone) = (tr!("ready", "pronto").into(), Tone::Good);
        } else if let Some(m) = RE_LAUNCH.captures(&msg) {
            self.busy.insert(num(&m[1]) as usize, (num(&m[2]), Instant::now()));
        } else if let Some(m) = RE_RELEASE.captures(&msg) {
            self.busy.remove(&(num(&m[1]) as usize));
        } else if let Some(m) = RE_PROMPT.captures(&msg) {
            self.requests += 1;
            self.tok_prompt += num(&m[1]);
            self.last_pp = m[2].parse().unwrap_or(0.0);
        } else if let Some(m) = RE_EVAL.captures(&msg) {
            self.tok_gen += num(&m[1]);
            self.last_tg = m[2].parse().unwrap_or(0.0);
            self.tg_hist.push_back(self.last_tg);
            if self.tg_hist.len() > 24 {
                self.tg_hist.pop_front();
            }
        } else if msg.contains("cleaning up before exit") {
            (self.status, self.status_tone) = (tr!("stopping…", "arresto…").into(), Tone::Warning);
        }
        self.warns += u64::from(level == "W");
        self.errors += u64::from(level == "E");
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
    use std::time::Duration;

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
