//! Fleet events worth telling the user: a server crashed, ran out of memory, a router evicted or
//! failed to load a model, requests queue up, Corral gave up restarting something, a rule acted.
//! The last `KEEP` stay in memory for the screens (`recent`, `since`); the Corral in charge of a
//! server also appends them to <data>/events.jsonl (one JSON per line, rotated at `FILE_MAX`) for
//! the CLI and for later.

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::common::*;
use crate::dashboard::Tone;

pub const KEEP: usize = 200;
const FILE_MAX: u64 = 1 << 20;
/// Requests waiting this long for a slot make an alert.
pub const QUEUE_PATIENCE: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Kind {
    /// ended by itself with this code; its log's last error line
    Crashed {
        code: i32,
        error: String,
    },
    /// a log line that says memory ran out
    OutOfMemory {
        line: String,
    },
    /// the router unloaded the model to make room (for `by`, "" = not known)
    Evicted {
        by: String,
    },
    LoadFailed {
        code: Option<i64>,
    },
    QueueGrowing {
        waiting: u64,
        secs: u64,
    },
    /// crashed too often: not restarted again
    GaveUp {
        restarts: usize,
        error: String,
    },
    PinReloaded,
    PinGaveUp,
    TtlUnloaded {
        idle_min: u64,
    },
    RuleFailed {
        error: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    /// its number in this Corral (0 when read back from the file)
    #[serde(default, skip_serializing)]
    pub seq: u64,
    /// unix time
    pub at: u64,
    /// the computer ("" = this one), the server (alias or profile), the router's model ("" = the server)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
    pub server: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(flatten)]
    pub kind: Kind,
}

impl Alert {
    /// "coding · coder", "qwen".
    pub fn who(&self) -> String {
        let s = if self.model.is_empty() { self.server.clone() } else { format!("{} · {}", self.server, self.model) };
        if self.host.is_empty() { s } else { format!("{s} @{}", self.host) }
    }

    /// One line for a toast, a list, the CLI.
    pub fn text(&self) -> String {
        let who = self.who();
        let tail = |s: &str| if s.is_empty() { String::new() } else { format!(" · {}", clip(s, 140)) };
        match &self.kind {
            Kind::Crashed { code, error } => {
                trf!("{who} crashed (code {code}){}", "{who} si è fermato (codice {code}){}", tail(error))
            }
            Kind::OutOfMemory { line } => trf!("{who}: out of memory{}", "{who}: memoria esaurita{}", tail(line)),
            Kind::Evicted { by } if by.is_empty() => {
                trf!("{who}: unloaded by the router to make room", "{who}: scaricato dal router per fare spazio")
            }
            Kind::Evicted { by } => trf!(
                "{who}: unloaded by the router to make room for {by}",
                "{who}: scaricato dal router per fare spazio a {by}"
            ),
            Kind::LoadFailed { code } => {
                let code = code.map_or(String::new(), |c| format!(" ({c})"));
                trf!("{who}: failed to load{code}", "{who}: caricamento fallito{code}")
            }
            Kind::QueueGrowing { waiting, secs } => trf!(
                "{who}: {waiting} requests waiting for a slot for {secs} s",
                "{who}: {waiting} richieste in attesa di uno slot da {secs} s"
            ),
            Kind::GaveUp { restarts, error } => trf!(
                "{who} crashed {restarts} times in a row: it stays down{}",
                "{who} si è fermato {restarts} volte di fila: resta fermo{}",
                tail(error)
            ),
            Kind::PinReloaded => trf!("{who}: pinned, loading it again", "{who}: fissato, lo ricarico"),
            Kind::PinGaveUp => trf!(
                "{who}: pinned, but it doesn't load: no more tries",
                "{who}: fissato, ma non si carica: smetto di riprovare"
            ),
            Kind::TtlUnloaded { idle_min } => {
                trf!("{who}: idle for {idle_min} min, unloaded", "{who}: inattivo da {idle_min} min, scaricato")
            }
            Kind::RuleFailed { error } => {
                trf!("{who}: rule not applied{}", "{who}: regola non applicata{}", tail(error))
            }
        }
    }

    /// How bad: the colour a screen gives it.
    pub fn tone(&self) -> Tone {
        match self.kind {
            Kind::Crashed { .. } | Kind::OutOfMemory { .. } | Kind::LoadFailed { .. } | Kind::GaveUp { .. } => {
                Tone::Bad
            }
            Kind::Evicted { .. } | Kind::QueueGrowing { .. } | Kind::PinGaveUp | Kind::RuleFailed { .. } => {
                Tone::Warning
            }
            Kind::PinReloaded | Kind::TtlUnloaded { .. } => Tone::Info,
        }
    }
}

/// A log line that says memory ran out (CUDA, HIP, Vulkan, Metal, the CPU allocator).
pub fn out_of_memory(line: &str) -> bool {
    let l = line.to_lowercase();
    const SIGNS: [&str; 9] = [
        "out of memory",
        "outofdevicememory",
        "outofhostmemory",
        "failed to allocate",
        "unable to allocate",
        "cudamalloc failed",
        "hipmalloc failed",
        "not enough memory",
        "insufficient memory",
    ];
    SIGNS.iter().any(|s| l.contains(s))
}

/// Requests waiting for a slot: an alert once they have waited `QUEUE_PATIENCE`, again only after
/// the queue emptied.
#[derive(Clone, Debug, Default)]
pub struct QueueWatch {
    since: Option<Instant>,
    told: bool,
}

impl QueueWatch {
    /// `waiting` now (llama-server's requests_deferred): Some((waiting, seconds)) when it's time to tell.
    pub fn see(&mut self, now: Instant, waiting: f64) -> Option<(u64, u64)> {
        if waiting < 1.0 {
            (self.since, self.told) = (None, false);
            return None;
        }
        let since = *self.since.get_or_insert(now);
        let waited = now.saturating_duration_since(since);
        if self.told || waited < QUEUE_PATIENCE {
            return None;
        }
        self.told = true;
        Some((waiting as u64, waited.as_secs()))
    }
}

/// The alerts in memory: the last `KEEP`, numbered.
#[derive(Default)]
pub struct Log {
    items: VecDeque<Alert>,
    next: u64,
}

impl Log {
    pub fn push(&mut self, mut a: Alert) -> Alert {
        self.next += 1;
        a.seq = self.next;
        self.items.push_back(a.clone());
        while self.items.len() > KEEP {
            self.items.pop_front();
        }
        a
    }

    /// The ones after number `seq` (0 = all), oldest first.
    pub fn since(&self, seq: u64) -> Vec<Alert> {
        self.items.iter().filter(|a| a.seq > seq).cloned().collect()
    }
}

static LOG: Mutex<Log> = Mutex::new(Log { items: VecDeque::new(), next: 0 });

pub fn events_path() -> PathBuf {
    BASE.join("events.jsonl")
}

/// Tell the screens; `record`: also into events.jsonl (the Corral in charge of the server).
pub fn push(host: &str, server: &str, model: &str, kind: Kind, record: bool) -> Alert {
    let a = Alert { seq: 0, at: unix_now(), host: host.into(), server: server.into(), model: model.into(), kind };
    let a = lock(&LOG).push(a);
    if record {
        let _ = append(&events_path(), &a);
    }
    a
}

/// The alerts after number `seq` (0 = all kept), oldest first.
pub fn since(seq: u64) -> Vec<Alert> {
    lock(&LOG).since(seq)
}

/// The last `n` alerts, oldest first.
pub fn recent(n: usize) -> Vec<Alert> {
    let all = since(0);
    all[all.len().saturating_sub(n)..].to_vec()
}

/// One more line in `path`; past `FILE_MAX` the file becomes <name>.1.jsonl (the older one goes).
pub fn append(path: &Path, a: &Alert) -> std::io::Result<()> {
    if fs::metadata(path).is_ok_and(|m| m.len() >= FILE_MAX) {
        let _ = fs::rename(path, path.with_extension("1.jsonl"));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let line = serde_json::to_string(a).map_err(std::io::Error::other)? + "\n";
    // one write: another Corral appending at the same moment can't land in the middle of the line
    OpenOptions::new().create(true).append(true).open(path)?.write_all(line.as_bytes())
}

/// The last `n` alerts written to `path` (and its rotated file), oldest first; lines that can't
/// be read are skipped.
#[allow(dead_code)] // not used yet: the control room shows this process's alerts (`recent`)
pub fn read(path: &Path, n: usize) -> Vec<Alert> {
    let mut out = vec![];
    for p in [path.with_extension("1.jsonl"), path.to_path_buf()] {
        let text = fs::read_to_string(p).unwrap_or_default();
        out.extend(text.lines().filter_map(|l| serde_json::from_str::<Alert>(l).ok()));
    }
    out[out.len().saturating_sub(n)..].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alert(kind: Kind) -> Alert {
        Alert { seq: 0, at: 1, host: String::new(), server: "coding".into(), model: "coder".into(), kind }
    }

    /// Corrals appending at the same moment (each its own file handle): every line stays whole.
    #[test]
    fn lines_appended_together_stay_whole() {
        let dir = std::env::temp_dir().join(format!("corral-alerts-{}", std::process::id()));
        let path = dir.join("events.jsonl");
        let _ = fs::remove_dir_all(&dir);
        let writers: Vec<_> = (0..8)
            .map(|w| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for i in 0..200 {
                        let mut a = alert(Kind::Crashed { code: i, error: "e".repeat(300) });
                        a.server = format!("server-{w}-{}", "x".repeat(200));
                        append(&path, &a).unwrap();
                    }
                })
            })
            .collect();
        writers.into_iter().for_each(|w| w.join().unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 1600);
        assert!(text.lines().all(|l| serde_json::from_str::<Alert>(l).is_ok()), "a line cut in two");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn out_of_memory_in_the_words_of_each_backend() {
        let oom = [
            "0.01.2 E ggml_backend_cuda_buffer_type_alloc_buffer: allocating 9000 MiB on device 0: cudaMalloc failed: out of memory",
            "[53093] 0.02.0 E llama_model_load: error loading model: vk::Device::allocateMemory: ErrorOutOfDeviceMemory",
            "ggml_metal_buffer_init: error: failed to allocate buffer, size = 12000.00 MiB",
            "E alloc: hipMalloc failed: out of memory",
            "std::bad_alloc: not enough memory",
        ];
        assert!(oom.iter().all(|l| out_of_memory(l)), "{oom:?}");
        assert!(!out_of_memory("0.00.1 I srv load_model: loading model 'm.gguf'"));
        assert!(!out_of_memory("memory measured for model name=a"));
    }

    #[test]
    fn a_queue_is_told_once_after_thirty_seconds() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut q = QueueWatch::default();
        assert_eq!(q.see(at(0), 2.0), None);
        assert_eq!(q.see(at(29), 3.0), None);
        assert_eq!(q.see(at(31), 3.0), Some((3, 31)));
        assert_eq!(q.see(at(60), 5.0), None, "told already");
        assert_eq!(q.see(at(61), 0.0), None, "emptied");
        assert_eq!(q.see(at(62), 1.0), None);
        assert_eq!(q.see(at(93), 1.0), Some((1, 31)), "a new queue");
    }

    #[test]
    fn the_last_ones_in_memory_numbered() {
        let mut log = Log::default();
        for i in 0..(KEEP + 5) {
            log.push(alert(Kind::TtlUnloaded { idle_min: i as u64 }));
        }
        let all = log.since(0);
        assert_eq!(all.len(), KEEP);
        assert_eq!((all[0].seq, all[KEEP - 1].seq), (6, KEEP as u64 + 5));
        assert_eq!(log.since(KEEP as u64 + 3).len(), 2);
        // the global one
        let a = push("", "srv", "", Kind::PinReloaded, false);
        assert!(since(a.seq - 1).iter().any(|x| x.seq == a.seq));
        assert!(recent(1).len() == 1);
    }

    #[test]
    fn texts_and_tones() {
        let t = alert(Kind::Crashed { code: 1, error: "cudaMalloc failed".into() }).text();
        assert_eq!(t, "coding · coder si è fermato (codice 1) · cudaMalloc failed");
        assert_eq!(
            alert(Kind::Evicted { by: "chat".into() }).text(),
            "coding · coder: scaricato dal router per fare spazio a chat"
        );
        assert_eq!(alert(Kind::LoadFailed { code: Some(1) }).text(), "coding · coder: caricamento fallito (1)");
        let q =
            Alert { model: String::new(), host: "box".into(), ..alert(Kind::QueueGrowing { waiting: 3, secs: 31 }) };
        assert_eq!(q.text(), "coding @box: 3 richieste in attesa di uno slot da 31 s");
        assert_eq!(q.tone(), Tone::Warning);
        assert_eq!(alert(Kind::GaveUp { restarts: 3, error: String::new() }).tone(), Tone::Bad);
        assert_eq!(alert(Kind::TtlUnloaded { idle_min: 5 }).tone(), Tone::Info);
        for k in [
            Kind::OutOfMemory { line: "x".into() },
            Kind::PinReloaded,
            Kind::PinGaveUp,
            Kind::RuleFailed { error: "e".into() },
        ] {
            assert!(!alert(k).text().is_empty());
        }
    }

    #[test]
    fn written_one_per_line_rotated_and_read_back() {
        let dir = BASE.join(format!("alerts-{}", std::process::id()));
        let path = dir.join("events.jsonl");
        let a = alert(Kind::Crashed { code: 139, error: "segfault".into() });
        append(&path, &a).unwrap();
        append(&path, &alert(Kind::Evicted { by: String::new() })).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.lines().next().unwrap().contains(r#""kind":"crashed","code":139"#), "{text}");
        let back = read(&path, 10);
        assert_eq!(back.len(), 2);
        assert_eq!(back[0], Alert { seq: 0, ..a.clone() });
        assert_eq!(read(&path, 1).len(), 1);
        // a full file is rotated: the old lines are still read, before the new ones
        let filler = format!("{}\n", "x".repeat(1023));
        fs::write(&path, filler.repeat(1025)).unwrap();
        append(&path, &a).unwrap();
        assert!(dir.join("events.1.jsonl").exists());
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1);
        assert_eq!(read(&path, 10).len(), 1, "the filler isn't an alert");
        let _ = fs::remove_dir_all(&dir);
    }
}
