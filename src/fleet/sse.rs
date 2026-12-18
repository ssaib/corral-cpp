//! A router's events: GET /models/sse, a text/event-stream of `data: {json}` blocks, read by a
//! thread of its own that reconnects with a growing pause. A build without it answers 404: the
//! router's supervisor then reads GET /models every second as before.
//!
//! What llama.cpp b13435 sends (one JSON per `data:` line, the kind in its "event" field):
//! `{"model":"b","event":"model_status","data":{"status":"loading"}}`,
//! `{"model":"b","event":"status_change","data":{"status":"loading","progress":{"stages":[..],"current":"text_model","value":0.5}}}`,
//! `{"model":"b","event":"status_change","data":{"status":"loaded","info":{..},"memory":{"n_ctx":2048,"devices":[..]}}}`,
//! `{"model":"a","event":"status_change","data":{"status":"unloaded","exit_code":0}}`.
//! model_memory, download_progress, model_remove and models_reload are read leniently: their
//! fields are not pinned down by a real sample yet.

use std::io::Read;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::router::{self, Memory, MemoryUse};

/// One event block: its `event:` name ("" = none) and its `data:` lines joined by newlines.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Block {
    pub event: String,
    pub data: String,
}

/// An event stream read in pieces of any size: `push` returns the blocks a piece completed.
#[derive(Default)]
pub struct Parser {
    partial: Vec<u8>,
    block: Block,
    any: bool,
}

impl Parser {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Block> {
        self.partial.extend_from_slice(bytes);
        let mut out = vec![];
        while let Some(i) = self.partial.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=i).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if self.any {
                    out.push(std::mem::take(&mut self.block));
                }
                self.any = false;
                continue;
            }
            if line.starts_with(':') {
                continue; // a comment: keep-alive
            }
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "data" => {
                    if self.any && !self.block.data.is_empty() {
                        self.block.data.push('\n');
                    }
                    self.block.data.push_str(value);
                    self.any = true;
                }
                "event" => {
                    self.block.event = value.to_string();
                    self.any = true;
                }
                _ => {} // id:, retry: — not used
            }
        }
        out
    }
}

/// What a router event says about one of its models.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// its state now (loading, loaded, unloaded, sleeping, downloading…), with what came along
    Status {
        model: String,
        status: String,
        progress: Option<f64>,
        exit: Option<i64>,
        memory: Option<MemoryUse>,
    },
    /// what it was measured to need
    Memory {
        model: String,
        memory: Memory,
    },
    Download {
        model: String,
        progress: Option<f64>,
    },
    Removed {
        model: String,
    },
    /// the list of models changed: read it again
    Reload,
}

/// 0..1 from a progress field: a number, {"value": x}, or {"downloaded": n, "total": m}.
fn progress(v: &Value) -> Option<f64> {
    let n = v.as_f64().or_else(|| v["value"].as_f64()).or_else(|| {
        let (done, total) = (v["downloaded"].as_f64()?, v["total"].as_f64()?);
        (total > 0.0).then(|| done / total)
    })?;
    Some(if n > 1.0 { n / 100.0 } else { n }.clamp(0.0, 1.0))
}

/// The router event in a block; None: not one (or not understood).
pub fn event(b: &Block) -> Option<Event> {
    let v: Value = serde_json::from_str(&b.data).ok()?;
    let kind = v["event"].as_str().unwrap_or(&b.event);
    let model = v["model"].as_str().unwrap_or_default().to_string();
    let d = &v["data"];
    match kind {
        "model_status" | "status_change" => Some(Event::Status {
            model,
            status: d["status"].as_str().or_else(|| d["value"].as_str())?.to_string(),
            progress: progress(&d["progress"]),
            exit: d["exit_code"].as_i64(),
            memory: router::parse_usage(&d["memory"]),
        }),
        "model_memory" => {
            let m = if d.get("memory").is_some() { &d["memory"] } else { d };
            // the whole /models "memory" object, or one measurement (what a loaded model takes)
            let memory = router::parse_memory(m).filter(|x| !x.status.is_empty() || x.min.is_some()).or_else(|| {
                router::parse_usage(m).map(|u| Memory {
                    status: "measured".into(),
                    effective: Some(u),
                    ..Memory::default()
                })
            })?;
            Some(Event::Memory { model, memory })
        }
        "download_progress" => {
            Some(Event::Download { model, progress: progress(&d["progress"]).or_else(|| progress(d)) })
        }
        "model_remove" => Some(Event::Removed { model }),
        "models_reload" => Some(Event::Reload),
        _ => None,
    }
}

/// What the reader thread tells the supervisor.
#[derive(Clone, Debug, PartialEq)]
pub enum Feed {
    /// connected: what was missed meanwhile is only in GET /models
    Up,
    Event(Event),
    /// the connection dropped (why); it tries again after a pause
    Down(String),
    /// this build has no /models/sse: it doesn't try again
    Unsupported,
}

/// The pause before the `n`th attempt in a row: 1, 2, 4… up to 30 s.
pub fn backoff(n: u32) -> Duration {
    Duration::from_secs(1u64 << n.saturating_sub(1).min(5)).min(Duration::from_secs(30))
}

// a quiet stream is read again after this long (an idle router sends nothing): the reconnection
// costs one request, and a thread whose server went away notices within it
static SSE: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::AgentBuilder::new()
        .user_agent("corral")
        .timeout_connect(Duration::from_secs(3))
        .timeout_read(Duration::from_secs(20))
        .try_proxy_from_env(false)
        .build()
});

/// Follow `base`/models/sse until `on` turns false or the receiver goes.
pub fn follow(base: String, key: String, on: Arc<AtomicBool>, tx: Sender<Feed>) {
    let mut failures = 0;
    while on.load(Ordering::Relaxed) {
        let mut r = SSE.get(&format!("{base}/models/sse")).set("Accept", "text/event-stream");
        if !key.is_empty() {
            r = r.set("Authorization", &format!("Bearer {key}"));
        }
        let why = match r.call() {
            Err(ureq::Error::Status(404 | 405 | 501, _)) => {
                let _ = tx.send(Feed::Unsupported);
                return;
            }
            Err(e) => e.to_string(),
            Ok(resp) => {
                if tx.send(Feed::Up).is_err() {
                    return;
                }
                let t0 = Instant::now();
                let mut body = resp.into_reader();
                let mut parser = Parser::default();
                let mut buf = [0u8; 8192];
                let why = loop {
                    if !on.load(Ordering::Relaxed) {
                        return;
                    }
                    match body.read(&mut buf) {
                        Ok(0) => break String::from("end of stream"),
                        Ok(n) => {
                            for e in parser.push(&buf[..n]).iter().filter_map(event) {
                                if tx.send(Feed::Event(e)).is_err() {
                                    return;
                                }
                            }
                        }
                        Err(e) => break e.to_string(),
                    }
                };
                if t0.elapsed() > Duration::from_secs(10) {
                    failures = 0; // it worked for a while: a fresh start
                }
                why
            }
        };
        failures += 1;
        if tx.send(Feed::Down(why)).is_err() {
            return;
        }
        let until = Instant::now() + backoff(failures);
        while Instant::now() < until && on.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_from_pieces_of_any_size() {
        let text = "data: {\"model\":\"a\",\"event\":\"status_change\",\"data\":{\"status\":\"unloaded\",\"exit_code\":0}}\r\n\r\n\
                    : keep-alive\n\nevent: custom\ndata: line1\ndata: line2\nid: 7\n\n";
        let whole = Parser::default().push(text.as_bytes());
        assert_eq!(whole.len(), 2);
        assert_eq!(whole[1], Block { event: "custom".into(), data: "line1\nline2".into() });
        // byte by byte (a cut in the middle of a line, of a UTF-8 character, of the blank line)
        let mut p = Parser::default();
        let mut pieces = vec![];
        for b in text.as_bytes() {
            pieces.extend(p.push(&[*b]));
        }
        assert_eq!(pieces, whole);
        // a block not finished yet waits for its blank line
        let mut p = Parser::default();
        assert!(p.push(b"data: {\"x\":1}\n").is_empty());
        assert_eq!(p.push(b"\n").len(), 1);
    }

    #[test]
    fn router_events_as_llama_cpp_sends_them() {
        let ev = |data: &str| event(&Block { event: String::new(), data: data.into() });
        // b13435, captured from a real router
        let loading = ev(
            r#"{"model":"b","event":"status_change","data":{"status":"loading","progress":{"stages":["text_model"],"current":"text_model","value":0.5}}}"#,
        );
        assert_eq!(
            loading,
            Some(Event::Status {
                model: "b".into(),
                status: "loading".into(),
                progress: Some(0.5),
                exit: None,
                memory: None
            })
        );
        let loaded = ev(r#"{"model":"b","event":"status_change","data":{"status":"loaded","info":{"id":"b"},
            "memory":{"n_ctx":2048,"devices":[{"kind":"host","name":"Host","model":143025408,"context":47185920,"compute":17483808}]}}}"#);
        let Some(Event::Status { memory: Some(m), .. }) = loaded else { panic!("{loaded:?}") };
        assert_eq!((m.n_ctx, m.bytes()), (2048, 143025408 + 47185920 + 17483808));
        let failed = ev(r#"{"model":"c","event":"status_change","data":{"status":"unloaded","exit_code":1}}"#);
        assert!(matches!(failed, Some(Event::Status { exit: Some(1), .. })));
        assert!(matches!(
            ev(r#"{"model":"c","event":"model_status","data":{"status":"loading"}}"#),
            Some(Event::Status { .. })
        ));
        // the other kinds, read leniently
        let mem =
            ev(r#"{"model":"a","event":"model_memory","data":{"status":"measured","min":{"n_ctx":512,"devices":[]}}}"#);
        assert!(matches!(mem, Some(Event::Memory { memory: Memory { ref status, .. }, .. }) if status == "measured"));
        let mem = ev(
            r#"{"model":"a","event":"model_memory","data":{"memory":{"n_ctx":512,"devices":[{"kind":"device","name":"CUDA0","model":1}]}}}"#,
        );
        assert!(matches!(mem, Some(Event::Memory { memory: Memory { effective: Some(_), .. }, .. })));
        let dl = ev(r#"{"model":"a","event":"download_progress","data":{"downloaded":50,"total":200}}"#);
        assert_eq!(dl, Some(Event::Download { model: "a".into(), progress: Some(0.25) }));
        let dl = ev(r#"{"model":"a","event":"download_progress","data":{"progress":40}}"#);
        assert_eq!(dl, Some(Event::Download { model: "a".into(), progress: Some(0.4) }), "a percentage");
        assert_eq!(ev(r#"{"model":"a","event":"model_remove","data":{}}"#), Some(Event::Removed { model: "a".into() }));
        assert_eq!(ev(r#"{"event":"models_reload"}"#), Some(Event::Reload));
        assert_eq!(ev(r#"{"event":"something_new"}"#), None);
        assert_eq!(ev("not json"), None);
        // the kind in the event: line instead
        let b = Block { event: "model_remove".into(), data: r#"{"model":"z"}"#.into() };
        assert_eq!(event(&b), Some(Event::Removed { model: "z".into() }));
    }

    #[test]
    fn reconnecting_waits_longer_each_time() {
        let secs: Vec<u64> = (1..=8).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(backoff(0).as_secs(), 1);
    }

    #[test]
    fn a_build_without_events_is_told_once() {
        // a server that answers 404 to everything: no retry loop
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            for s in l.incoming().flatten() {
                let mut r = BufReader::new(&s);
                let mut line = String::new();
                while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let _ = (&s).write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        let (tx, rx) = std::sync::mpsc::channel();
        follow(base, String::new(), Arc::new(AtomicBool::new(true)), tx);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Feed::Unsupported]);
    }

    #[test]
    fn events_then_a_dropped_connection() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            let Some(Ok(s)) = l.incoming().next() else { return };
            let mut r = BufReader::new(&s);
            let mut line = String::new();
            while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let body = "data: {\"model\":\"a\",\"event\":\"model_status\",\"data\":{\"status\":\"loading\"}}\n\n";
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let _ = (&s).write_all(head.as_bytes());
            let _ = (&s).write_all(body.as_bytes());
            // then the router goes away (the listener closes with this thread)
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let on = Arc::new(AtomicBool::new(true));
        let off = on.clone();
        let t = thread::spawn(move || follow(base, String::new(), on, tx));
        let first: Vec<Feed> = (0..3).filter_map(|_| rx.recv_timeout(Duration::from_secs(5)).ok()).collect();
        off.store(false, Ordering::Relaxed);
        t.join().unwrap();
        assert_eq!(first[0], Feed::Up);
        assert!(
            matches!(&first[1], Feed::Event(Event::Status { model, status, .. }) if model == "a" && status == "loading")
        );
        assert!(matches!(first[2], Feed::Down(_)), "{first:?}");
    }
}
