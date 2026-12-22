//! The arena: the same prompt to several running models at once (single servers, a router's
//! models, a host's servers through their tunnel), each answer streamed with its own numbers:
//! time to the first token, tokens/s, tokens, why it ended. Logic only: `tui::arena` draws it.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::common::*;
use crate::server::Server;

/// Contenders at most: more columns than this don't read side by side.
pub const MOST: usize = 4;

/// Where one contender answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target {
    /// what the screens call it: the alias, "model · router" for a router's, "…@host" elsewhere
    pub label: String,
    /// its server's `Server::id` (0 = none): its address is read again before each run (a restart
    /// may have moved the port)
    pub server: u64,
    /// http://host:port
    pub base: String,
    pub key: String,
    /// the router's model id ("" = a single-model server)
    pub model: String,
    /// "" = ready; else what it is doing (loading, or a router's model state: unloaded, …)
    pub state: String,
}

/// A running server as the arena sees it (taken from a `Server`, or made up by the tests).
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub id: u64,
    pub alias: String,
    /// the computer it runs on ("" = this one)
    pub host: String,
    pub base: String,
    pub key: String,
    pub ready: bool,
    pub router: bool,
    /// a router's models: (id, state)
    pub models: Vec<(String, String)>,
}

impl Seen {
    pub fn of(s: &Server) -> Self {
        let mut models: Vec<(String, String)> =
            s.dash.m.models.iter().map(|m| (m.id.clone(), m.state.clone())).collect();
        if models.is_empty() {
            // a host's router before its first poll: the models its host listed (chat ones)
            let chat = s.served().iter().filter(|m| m.usage.is_empty() || m.usage == "chat");
            models = chat.map(|m| (m.id.clone(), String::new())).collect();
        }
        Self {
            id: s.id,
            alias: s.dash.alias().to_string(),
            host: s.host().unwrap_or("").to_string(),
            base: s.base.clone(),
            key: s.api_key.clone(),
            ready: s.dash.m.health == "ok",
            router: s.dash.is_router(),
            models,
        }
    }
}

/// What can answer now: each running single server, and each model of a running router (an
/// unloaded one loads on the first request).
pub fn offers(seen: &[Seen]) -> Vec<Target> {
    let mut out = vec![];
    for s in seen {
        let at = if s.host.is_empty() { String::new() } else { format!("@{}", s.host) };
        let base = Target { server: s.id, base: s.base.clone(), key: s.key.clone(), ..Target::default() };
        if !s.router {
            let state = if s.ready { String::new() } else { tr!("loading", "caricamento").to_string() };
            out.push(Target { label: format!("{}{at}", s.alias), state, ..base });
            continue;
        }
        for (id, state) in &s.models {
            let state = match state.as_str() {
                "loaded" | "" if s.ready => String::new(),
                "" => tr!("loading", "caricamento").to_string(),
                other => other.to_string(),
            };
            let label = format!("{id} · {}{at}", s.alias);
            out.push(Target { label, model: id.clone(), state, ..base.clone() });
        }
    }
    out
}

/// The servers of `servers` that are running, for `offers`.
pub fn seen(servers: &[Server]) -> Vec<Seen> {
    servers.iter().filter(|s| s.running()).map(Seen::of).collect()
}

/// `t` with the address its server has now (None = that server is gone or ended).
pub fn refreshed(t: &Target, servers: &[Server]) -> Option<Target> {
    if t.server == 0 {
        return Some(t.clone());
    }
    let s = servers.iter().find(|s| s.id == t.server && s.running())?;
    Some(Target { base: s.base.clone(), key: s.api_key.clone(), ..t.clone() })
}

/// What every contender gets besides the prompt.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// "" = none
    pub system: String,
    /// None = the server's
    pub temperature: Option<f64>,
    pub max_tokens: u64,
    /// all at once (true), or one after the other: on the same GPU, each alone measures its
    /// own speed
    pub together: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { system: String::new(), temperature: None, max_tokens: 512, together: true }
    }
}

/// A typed temperature: "" or "-" = the server's.
pub fn temperature(s: &str) -> Result<Option<f64>, String> {
    let s = s.trim().replace(',', ".");
    if s.is_empty() || s == "-" {
        return Ok(None);
    }
    match s.parse::<f64>() {
        Ok(t) if (0.0..=5.0).contains(&t) => Ok(Some(t)),
        _ => Err(tr!("a temperature from 0 to 5 (e.g. 0.7)", "una temperatura da 0 a 5 (es. 0.7)").into()),
    }
}

/// A typed token limit: 1 to 65536.
pub fn max_tokens(s: &str) -> Result<u64, String> {
    match s.trim().parse::<u64>() {
        Ok(n) if (1..=65536).contains(&n) => Ok(n),
        _ => Err(tr!("a number of tokens from 1 to 65536", "un numero di token da 1 a 65536").into()),
    }
}

/// The body of the streamed chat request.
pub fn body(opts: &Options, model: &str, prompt: &str) -> Value {
    let mut messages = vec![];
    if !opts.system.trim().is_empty() {
        messages.push(json!({"role": "system", "content": opts.system}));
    }
    messages.push(json!({"role": "user", "content": prompt}));
    let mut b = json!({
        "messages": messages,
        "stream": true,
        "max_tokens": opts.max_tokens,
        "stream_options": {"include_usage": true},
    });
    if let Some(t) = opts.temperature {
        b["temperature"] = t.into();
    }
    if !model.is_empty() {
        b["model"] = model.into(); // a router needs it to pick the model
    }
    b
}

/// What one line of the event stream carries.
#[derive(Debug, Default, PartialEq)]
pub struct Piece {
    pub thinking: String,
    pub text: String,
    pub finish: Option<String>,
    /// generated and prompt tokens, generation tokens/s (llama-server's timings, or the usage)
    pub tokens: Option<u64>,
    pub prompt_tokens: Option<u64>,
    pub tps: Option<f64>,
    /// speculative decoding: tokens drafted, and accepted
    pub drafted: Option<(u64, u64)>,
    pub error: Option<String>,
}

/// One line of the stream ("data: {…}"; "error: {…}" from some builds); None = nothing in it.
pub fn piece(line: &str) -> Option<Piece> {
    let line = line.trim();
    let data = line.strip_prefix("data:").or_else(|| line.strip_prefix("error:"))?.trim();
    let v: Value = serde_json::from_str(data).ok()?;
    let mut p = Piece::default();
    if let Some(e) = v.get("error") {
        let msg = e["message"].as_str().or(e.as_str()).unwrap_or("error");
        p.error = Some(clip(msg.trim(), 200));
        return Some(p);
    }
    let choice = &v["choices"][0];
    let delta = &choice["delta"];
    p.thinking = delta["reasoning_content"].as_str().unwrap_or("").to_string();
    p.text = delta["content"].as_str().unwrap_or("").to_string();
    p.finish = choice["finish_reason"].as_str().map(String::from);
    let u = &v["usage"];
    p.tokens = u["completion_tokens"].as_u64();
    p.prompt_tokens = u["prompt_tokens"].as_u64();
    if let Some(t) = v.get("timings") {
        p.tokens = t["predicted_n"].as_u64().or(p.tokens);
        p.prompt_tokens = t["prompt_n"].as_u64().or(p.prompt_tokens);
        p.tps = t["predicted_per_second"].as_f64();
        if let (Some(n), Some(ok)) = (t["draft_n"].as_u64(), t["draft_n_accepted"].as_u64()) {
            p.drafted = Some((n, ok));
        }
    }
    Some(p)
}

/// The streamed answer, as it arrives.
#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Thinking(String),
    Text(String),
    /// time to the first token, measured where the answer is read
    First(Duration),
    End(End),
    Err(String),
}

/// An answer's numbers once it ended.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct End {
    pub tokens: u64,
    pub prompt_tokens: u64,
    /// generation tokens/s
    pub tps: f64,
    /// stop, length, … ("" = the stream ended without saying)
    pub finish: String,
    pub elapsed: Duration,
    pub drafted: Option<(u64, u64)>,
}

/// POST the prompt to `t` and stream the answer to `send` (false = nobody listens: stop).
/// An answer cut short (the connection lost, the server silent too long, a stream that ends
/// without a finish reason or `[DONE]`) ends with `Msg::Err`, never as a finished answer.
/// Blocking: run it in a thread.
pub fn stream(t: &Target, opts: &Options, prompt: &str, send: &mut dyn FnMut(Msg) -> bool) {
    stream_on(&HTTP_STREAM, t, opts, prompt, send);
}

fn stream_on(agent: &ureq::Agent, t: &Target, opts: &Options, prompt: &str, send: &mut dyn FnMut(Msg) -> bool) {
    let t0 = Instant::now();
    let mut req = agent.post(&format!("{}/v1/chat/completions", t.base));
    if !t.key.is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", t.key));
    }
    let resp = match req.send_json(body(opts, &t.model, prompt)) {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => {
            let text = r.into_string().unwrap_or_default();
            let msg = piece(&format!("data: {text}")).and_then(|p| p.error).unwrap_or_else(|| clip(text.trim(), 200));
            send(Msg::Err(format!("HTTP {code}: {msg}")));
            return;
        }
        Err(e) => {
            send(Msg::Err(e.to_string()));
            return;
        }
    };
    let mut r = BufReader::new(resp.into_reader().take(64 << 20));
    let (mut line, mut pieces, mut first) = (String::new(), 0u64, None);
    let mut end = End::default();
    let mut tps = None;
    let mut done = false; // "data: [DONE]" came
    let lost = loop {
        match r.read_line(&mut line) {
            Ok(0) => break None,
            Ok(_) => {}
            Err(e) => break Some(e.to_string()),
        }
        done |= line.trim().strip_prefix("data:").is_some_and(|d| d.trim() == "[DONE]");
        let p = piece(&line);
        line.clear();
        let Some(p) = p else { continue };
        if let Some(e) = p.error {
            send(Msg::Err(e));
            return;
        }
        for (s, thinking) in [(p.thinking, true), (p.text, false)] {
            if s.is_empty() {
                continue;
            }
            if first.is_none() {
                first = Some(t0.elapsed());
                if !send(Msg::First(t0.elapsed())) {
                    return;
                }
            }
            pieces += 1;
            if !send(if thinking { Msg::Thinking(s) } else { Msg::Text(s) }) {
                return;
            }
        }
        if let Some(f) = p.finish {
            end.finish = f;
        }
        end.tokens = p.tokens.unwrap_or(end.tokens);
        end.prompt_tokens = p.prompt_tokens.unwrap_or(end.prompt_tokens);
        tps = p.tps.or(tps);
        end.drafted = p.drafted.or(end.drafted);
    };
    if let Some(e) = lost {
        send(Msg::Err(trf!("interrupted after {pieces} pieces: {e}", "interrotta dopo {pieces} pezzi: {e}")));
        return;
    }
    if end.finish.is_empty() && !done {
        send(Msg::Err(trf!(
            "interrupted after {pieces} pieces: the stream ended without finishing",
            "interrotta dopo {pieces} pezzi: lo stream è finito senza concludere"
        )));
        return;
    }
    end.elapsed = t0.elapsed();
    if end.tokens == 0 {
        end.tokens = pieces; // a server that counts nothing: about one token a piece
    }
    let generating = end.elapsed.saturating_sub(first.unwrap_or_default()).as_secs_f64().max(1e-3);
    end.tps = tps.unwrap_or(end.tokens as f64 / generating);
    send(Msg::End(end));
}

/// `prompt` to every target, all together or one after the other (see `Options::together`); each
/// message comes with its target's index. Blocking: run it in a thread.
pub fn run(targets: &[Target], opts: &Options, prompt: &str, tx: &Sender<(usize, Msg)>) {
    if !opts.together {
        for (i, t) in targets.iter().enumerate() {
            let mut gone = false;
            stream(t, opts, prompt, &mut |m| {
                gone = tx.send((i, m)).is_err();
                !gone
            });
            if gone {
                return;
            }
        }
        return;
    }
    thread::scope(|s| {
        for (i, t) in targets.iter().enumerate() {
            let tx = tx.clone();
            s.spawn(move || stream(t, opts, prompt, &mut |m| tx.send((i, m)).is_ok()));
        }
    });
}

/// One contender's answer so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    pub thinking: String,
    pub text: String,
    /// pieces received (about a token each)
    pub pieces: u64,
    pub first: Option<Duration>,
    pub end: Option<Result<End, String>>,
    /// when the prompt left (None = never asked)
    pub started: Option<Instant>,
}

impl Answer {
    pub fn asked() -> Self {
        Self { started: Some(Instant::now()), ..Self::default() }
    }

    pub fn apply(&mut self, m: Msg) {
        match m {
            Msg::Thinking(s) => {
                self.thinking += &s;
                self.pieces += 1;
            }
            Msg::Text(s) => {
                self.text += &s;
                self.pieces += 1;
            }
            Msg::First(d) => {
                self.first = Some(d);
                // when its request left: one after the other, that's later than the prompt
                self.started = Instant::now().checked_sub(d).or(self.started);
            }
            Msg::End(e) => self.end = Some(Ok(e)),
            Msg::Err(e) => self.end = Some(Err(e)),
        }
    }

    pub fn running(&self) -> bool {
        self.started.is_some() && self.end.is_none()
    }

    /// The finished answer's numbers.
    pub fn done(&self) -> Option<&End> {
        self.end.as_ref().and_then(|e| e.as_ref().ok())
    }

    /// Tokens/s while it streams: pieces since the first one.
    pub fn live_tps(&self) -> f64 {
        let (Some(t0), Some(first)) = (self.started, self.first) else { return 0.0 };
        let since = t0.elapsed().saturating_sub(first).as_secs_f64();
        if since < 0.2 { 0.0 } else { self.pieces as f64 / since }
    }

    /// The text to copy or save: the answer, its reasoning first when there's no answer yet.
    pub fn copy_text(&self) -> String {
        if self.text.trim().is_empty() { self.thinking.clone() } else { self.text.clone() }
    }
}

/// The best of the finished answers, once at least two finished: (most tokens/s, quickest
/// first token), as indices.
pub fn best(answers: &[Answer]) -> (Option<usize>, Option<usize>) {
    let done: Vec<(usize, &End, Duration)> =
        answers.iter().enumerate().filter_map(|(i, a)| Some((i, a.done()?, a.first?))).collect();
    if done.len() < 2 {
        return (None, None);
    }
    let fast = done.iter().max_by(|a, b| a.1.tps.total_cmp(&b.1.tps)).map(|x| x.0);
    let quick = done.iter().min_by_key(|x| x.2).map(|x| x.0);
    (fast, quick)
}

/// Why the answer ended, in words.
pub fn finish_label(f: &str) -> String {
    match f {
        "" => tr!("ended", "finita").into(),
        "length" => tr!("length (max tokens)", "length (max token)").into(),
        other => other.to_string(),
    }
}

/// "0.42 s".
pub fn secs(d: Duration) -> String {
    format!("{:.2} s", d.as_secs_f64())
}

/// The comparison as a markdown document: the prompt and options, a table of the numbers, then
/// each answer.
pub fn markdown(date: &str, prompt: &str, opts: &Options, rows: &[(Target, Answer)]) -> String {
    let cell = |s: &str| s.replace('|', "\\|").replace('\n', " ");
    let mut md = trf!("# Arena · {date}\n\n", "# Arena · {date}\n\n");
    md += &format!("> {}\n\n", prompt.trim().replace('\n', "\n> "));
    let temp = opts.temperature.map_or(tr!("the server's", "quella del server").to_string(), |t| format!("{t}"));
    let how = if opts.together { tr!("all together", "tutti insieme") } else { tr!("one at a time", "uno alla volta") };
    md += &trf!(
        "- temperature: {temp} · max tokens: {} · {how}\n",
        "- temperatura: {temp} · token max: {} · {how}\n",
        opts.max_tokens
    );
    if !opts.system.trim().is_empty() {
        md += &trf!("- system prompt: {}\n", "- prompt di sistema: {}\n", cell(opts.system.trim()));
    }
    md += "\n";
    md += &format!(
        "| {} | {} | tok/s | {} | {} |\n|---|---:|---:|---:|---|\n",
        tr!("model", "modello"),
        tr!("first token", "primo token"),
        tr!("tokens", "token"),
        tr!("end", "fine")
    );
    for (t, a) in rows {
        let first = a.first.map_or("—".into(), secs);
        let line = match &a.end {
            Some(Ok(e)) => format!("{first} | {:.1} | {} | {}", e.tps, e.tokens, cell(&finish_label(&e.finish))),
            Some(Err(e)) => format!("{first} | — | {} | ✖ {}", a.pieces, cell(e)),
            None => format!("{first} | — | {} | {}", a.pieces, tr!("unfinished", "non finita")),
        };
        md += &format!("| {} | {line} |\n", cell(&t.label));
    }
    for (i, (t, a)) in rows.iter().enumerate() {
        md += &format!("\n## {}. {}\n\n", i + 1, t.label);
        if !a.thinking.trim().is_empty() {
            md += &format!(
                "<details><summary>{}</summary>\n\n{}\n\n</details>\n\n",
                tr!("reasoning", "ragionamento"),
                a.thinking.trim()
            );
        }
        md += a.text.trim();
        md += "\n";
    }
    md
}

/// Where the comparisons are saved: <data>/export/arena.
pub fn export_dir() -> PathBuf {
    BASE.join("export").join("arena")
}

/// Write `md` as a new file in `export_dir` (never over an earlier one of the same second).
pub fn save(md: &str) -> Result<PathBuf, String> {
    let dir = export_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let stamp = file_stamp();
    for n in 1.. {
        let name = if n == 1 { format!("arena-{stamp}.md") } else { format!("arena-{stamp}-{n}.md") };
        let path = dir.join(name);
        match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                return std::io::Write::write_all(&mut f, md.as_bytes())
                    .map(|()| path.clone())
                    .map_err(|e| format!("{}: {e}", path.display()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    unreachable!()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// A server on 127.0.0.1 answering every request with `reply` (status line included, e.g.
    /// "200 OK"), `body` as an event stream; the bodies it got come back through the receiver.
    pub(crate) fn sse_server(status: &'static str, body: String) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (body, tx) = (body.clone(), tx.clone());
                thread::spawn(move || {
                    let mut r = BufReader::new(&stream);
                    let mut length = 0;
                    loop {
                        let mut h = String::new();
                        if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                            break;
                        }
                        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut got = vec![0; length];
                    let _ = r.read_exact(&mut got);
                    let _ = tx.send(String::from_utf8_lossy(&got).to_string());
                    let kind = if status.starts_with("200") { "text/event-stream" } else { "application/json" };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let mut out = &stream;
                    let _ = out.write_all(head.as_bytes());
                    let _ = out.write_all(body.as_bytes());
                });
            }
        });
        (base, rx)
    }

    /// An event stream: `pieces` of content, then a finish reason and llama-server's timings.
    pub(crate) fn sse(pieces: &[&str], finish: &str, tps: f64) -> String {
        let mut s = String::new();
        for p in pieces {
            s += &format!("data: {}\n\n", json!({"choices": [{"delta": {"content": p}}]}));
        }
        s += &format!("data: {}\n\n", json!({"choices": [{"delta": {}, "finish_reason": finish}]}));
        s += &format!(
            "data: {}\n\n",
            json!({"choices": [], "timings": {"predicted_n": 42, "prompt_n": 7, "predicted_per_second": tps}})
        );
        s + "data: [DONE]\n\n"
    }

    fn target(base: &str, model: &str) -> Target {
        Target { label: "x".into(), base: base.into(), model: model.into(), ..Target::default() }
    }

    #[test]
    fn the_request_carries_the_options() {
        let o = Options { system: "be brief".into(), temperature: Some(0.2), max_tokens: 64, together: true };
        let b = body(&o, "alpha", "hi");
        assert_eq!(b["messages"][0]["role"], "system");
        assert_eq!(b["messages"][1]["content"], "hi");
        assert_eq!((b["max_tokens"].as_u64(), b["temperature"].as_f64()), (Some(64), Some(0.2)));
        assert_eq!(b["model"], "alpha");
        assert_eq!(b["stream"], true);
        let plain = body(&Options::default(), "", "hi");
        assert_eq!(plain["messages"].as_array().map(Vec::len), Some(1));
        assert!(plain.get("temperature").is_none() && plain.get("model").is_none());
        assert_eq!(temperature(" 0,7 "), Ok(Some(0.7)));
        assert_eq!(temperature("-"), Ok(None));
        assert!(temperature("9").is_err() && temperature("hot").is_err());
        assert_eq!(max_tokens("256"), Ok(256));
        assert!(max_tokens("0").is_err());
    }

    #[test]
    fn stream_lines_are_read() {
        let p = piece(r#"data: {"choices":[{"delta":{"reasoning_content":"hm","content":"ok"}}]}"#).unwrap();
        assert_eq!((p.thinking.as_str(), p.text.as_str()), ("hm", "ok"));
        let p = piece(r#"data: {"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"completion_tokens":9}}"#);
        let p = p.unwrap();
        assert_eq!((p.finish.as_deref(), p.tokens), (Some("length"), Some(9)));
        let t = r#"data: {"timings":{"predicted_n":5,"predicted_per_second":12.5,"draft_n":10,"draft_n_accepted":7}}"#;
        let p = piece(t).unwrap();
        assert_eq!((p.tokens, p.tps, p.drafted), (Some(5), Some(12.5), Some((10, 7))));
        assert_eq!(piece(r#"error: {"error":{"message":"boom"}}"#).unwrap().error.as_deref(), Some("boom"));
        assert_eq!(piece("data: [DONE]"), None);
        assert_eq!(piece(": keep-alive"), None);
    }

    #[test]
    fn contenders_are_the_running_servers_and_router_models() {
        let seen = [
            Seen { id: 1, alias: "qwen".into(), base: "http://a".into(), ready: true, ..Seen::default() },
            Seen { id: 2, alias: "big".into(), base: "http://b".into(), ..Seen::default() },
            Seen {
                id: 3,
                alias: "agents".into(),
                host: "box".into(),
                base: "http://c".into(),
                key: "k".into(),
                ready: true,
                router: true,
                models: vec![("planner".into(), "loaded".into()), ("coder".into(), "unloaded".into())],
            },
        ];
        let o = offers(&seen);
        let labels: Vec<&str> = o.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["qwen", "big", "planner · agents@box", "coder · agents@box"]);
        assert_eq!(o[0].state, "");
        assert_eq!(o[1].state, "caricamento");
        assert_eq!((o[2].model.as_str(), o[2].key.as_str(), o[2].state.as_str()), ("planner", "k", ""));
        assert_eq!(o[3].state, "unloaded");
        assert_eq!(refreshed(&o[0], &[]), None, "its server is gone");
        let free = Target { server: 0, ..o[0].clone() };
        assert_eq!(refreshed(&free, &[]), Some(free.clone()));
    }

    #[test]
    fn an_answer_streams_with_its_numbers() {
        let (base, bodies) = sse_server("200 OK", sse(&["Hel", "lo"], "stop", 33.5));
        let mut got = vec![];
        stream(&target(&base, "alpha"), &Options::default(), "hi", &mut |m| {
            got.push(m);
            true
        });
        assert!(bodies.recv().unwrap().contains("\"model\":\"alpha\""));
        assert!(matches!(got[0], Msg::First(_)));
        assert_eq!(got[1..3], [Msg::Text("Hel".into()), Msg::Text("lo".into())]);
        let Some(Msg::End(e)) = got.last() else { panic!("{got:?}") };
        assert_eq!((e.tokens, e.prompt_tokens, e.tps, e.finish.as_str()), (42, 7, 33.5, "stop"));
        let mut a = Answer::asked();
        for m in got {
            a.apply(m);
        }
        assert_eq!(a.text, "Hello");
        assert!(!a.running() && a.first.is_some());
    }

    #[test]
    fn errors_come_back_as_errors() {
        let (base, _) = sse_server("500 X", r#"{"error":{"message":"model not found"}}"#.into());
        let mut got = vec![];
        stream(&target(&base, ""), &Options::default(), "hi", &mut |m| {
            got.push(m);
            true
        });
        assert_eq!(got, [Msg::Err("HTTP 500: model not found".into())]);
        let mut got = vec![];
        stream(&target("http://127.0.0.1:1", ""), &Options::default(), "hi", &mut |m| {
            got.push(m);
            true
        });
        assert!(matches!(&got[..], [Msg::Err(_)]), "nobody listening: {got:?}");
    }

    /// A server that answers 200 with a chunked event stream: `first` (one chunk), then waits
    /// `pause`, then drops the connection without the terminating chunk (a crash, a reset).
    fn dying_server(first: String, pause: Duration) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let first = first.clone();
                thread::spawn(move || {
                    let mut r = BufReader::new(&stream);
                    let mut length = 0;
                    loop {
                        let mut h = String::new();
                        if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                            break;
                        }
                        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut got = vec![0; length];
                    let _ = r.read_exact(&mut got);
                    let mut out = &stream;
                    let head =
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
                    let _ = out.write_all(head.as_bytes());
                    let _ = out.write_all(format!("{:x}\r\n{first}\r\n", first.len()).as_bytes());
                    let _ = out.flush();
                    thread::sleep(pause);
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                });
            }
        });
        base
    }

    fn content(text: &str) -> String {
        format!("data: {}\n\n", json!({"choices": [{"delta": {"content": text}}]}))
    }

    fn collect(agent: &ureq::Agent, base: &str) -> Vec<Msg> {
        let mut got = vec![];
        stream_on(agent, &target(base, ""), &Options::default(), "hi", &mut |m| {
            got.push(m);
            true
        });
        got
    }

    /// A server that dies mid-answer, or goes silent past the read timeout, or ends the stream
    /// without a finish reason or [DONE]: the answer is interrupted, not finished (R2-2).
    #[test]
    fn an_answer_cut_short_is_an_error() {
        let base = dying_server(content("Hel"), Duration::from_millis(100));
        let got = collect(&HTTP_STREAM, &base);
        assert_eq!(got[1], Msg::Text("Hel".into()));
        assert!(matches!(got.last(), Some(Msg::Err(e)) if e.contains("interrotta")), "{got:?}");
        // silent longer than the agent waits
        let base = dying_server(content("Hel"), Duration::from_secs(3));
        let impatient = ureq::AgentBuilder::new().timeout_read(Duration::from_millis(500)).build();
        let got = collect(&impatient, &base);
        assert!(matches!(got.last(), Some(Msg::Err(e)) if e.contains("interrotta")), "{got:?}");
        // a stream closed cleanly but without saying it's over
        let (base, _) = sse_server("200 OK", content("Hel"));
        let got = collect(&HTTP_STREAM, &base);
        assert!(matches!(got.last(), Some(Msg::Err(e)) if e.contains("senza concludere")), "{got:?}");
        // [DONE] alone is a proper end
        let (base, _) = sse_server("200 OK", content("Hel") + "data: [DONE]\n\n");
        assert!(matches!(collect(&HTTP_STREAM, &base).last(), Some(Msg::End(_))));
        assert!(STREAM_SILENCE >= Duration::from_secs(600), "streams wait long for the first token");
    }

    #[test]
    fn several_at_once_or_one_after_the_other() {
        let (a, _) = sse_server("200 OK", sse(&["a"], "stop", 10.0));
        let (b, _) = sse_server("200 OK", sse(&["b"], "length", 20.0));
        for together in [true, false] {
            let (tx, rx) = mpsc::channel();
            let opts = Options { together, ..Options::default() };
            run(&[target(&a, ""), target(&b, "")], &opts, "hi", &tx);
            drop(tx);
            let mut answers = vec![Answer::asked(), Answer::asked()];
            for (i, m) in rx {
                answers[i].apply(m);
            }
            assert_eq!((answers[0].text.as_str(), answers[1].text.as_str()), ("a", "b"));
            let (fast, _) = best(&answers);
            assert_eq!(fast, Some(1));
        }
    }

    #[test]
    fn the_comparison_as_markdown() {
        let done = |text: &str, tps: f64| Answer {
            text: text.into(),
            first: Some(Duration::from_millis(420)),
            end: Some(Ok(End { tokens: 12, tps, finish: "stop".into(), ..End::default() })),
            ..Answer::default()
        };
        let failed = Answer { end: Some(Err("HTTP 500: x|y".into())), ..Answer::default() };
        let rows = vec![
            (Target { label: "qwen".into(), ..Target::default() }, done("Ciao!", 30.0)),
            (Target { label: "llama".into(), ..Target::default() }, failed),
        ];
        let opts = Options { system: "breve".into(), ..Options::default() };
        let md = markdown("2026-12-18 10:00:00", "saluta\nora", &opts, &rows);
        assert!(md.starts_with("# Arena · 2026-12-18 10:00:00\n\n> saluta\n> ora\n"), "{md}");
        assert!(md.contains("| qwen | 0.42 s | 30.0 | 12 | stop |"), "{md}");
        assert!(md.contains("✖ HTTP 500: x\\|y"), "{md}");
        assert!(md.contains("prompt di sistema: breve"), "{md}");
        assert!(md.contains("## 1. qwen\n\nCiao!\n"), "{md}");
        let path = save(&md).unwrap();
        assert!(path.starts_with(export_dir()));
        assert_eq!(fs::read_to_string(path).unwrap(), md);
    }
}
