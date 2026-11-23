//! The dashboard of a running llama-server: startup steps, slots, speeds, live metrics, a
//! filterable coloured log and a test prompt. `Dashboard` (see `crate::dashboard`) is what the
//! server is doing; here it's drawn. `Live` is the screen of one `server::Server`, `Servers` lists
//! the running ones.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::LazyLock;
use std::time::Instant;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};

use super::widgets::{Hit, List, Modal, bar, block, key, panel, wheel, wrapped};
use super::{Act, Answer, Ctx, Ev, Key, Screen, Task};
use crate::common::*;
use crate::dashboard::{Dashboard, LogLine, STEPS, Tone};
use crate::lang::pick;
use crate::remote::RpcLink;
use crate::server::{self, Chunk, Launch, Server};

const SIDE_W: u16 = 34;
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn spin() -> char {
    ['◐', '◓', '◑', '◒'][(START.elapsed().as_millis() / 166 % 4) as usize]
}

fn spark(vals: &VecDeque<f64>) -> String {
    let top = vals.iter().copied().fold(0.0, f64::max);
    let top = if top > 0.0 { top } else { 1.0 };
    vals.iter().map(|v| ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'][((v / top * 7.99) as usize).min(7)]).collect()
}

/// The colour of a status.
pub(crate) fn tone_color(tone: Tone) -> u32 {
    match tone {
        Tone::Info => CYAN,
        Tone::Good => OK,
        Tone::Warning => WARN,
        Tone::Bad => ERR,
    }
}

/// A log line as the log panel shows it: the clock, the actor in its colour, the message in the
/// colour of its level.
fn log_line(l: &LogLine) -> Line<'static> {
    let style = match l.level {
        'W' => st(WARN),
        'E' => bold(ERR),
        _ => st(FG),
    };
    let color = match l.actor.as_str() {
        "srv" => SRV,
        "slot" => SLOT,
        "load" => LOAD,
        "cmn" => DIM,
        _ => SIDE,
    };
    Line::from(vec![
        sp(format!("{}  ", l.clock), st(DIM)),
        sp(format!("{:<12}", l.actor), bold(color)),
        sp(l.msg.clone(), style),
    ])
}

impl Dashboard {
    fn startup(&self) -> Paragraph<'static> {
        let alive = self.exit_code.is_none();
        let w = STEPS.iter().map(|s| len(pick(s.0))).max().unwrap_or(0);
        let mut t: Vec<Line> = STEPS
            .iter()
            .enumerate()
            .map(|(i, (label, _))| {
                let state = if i == 2 && self.info.mmproj.is_empty() {
                    sp(tr!("– skipped", "– saltato"), st(DIM))
                } else if i < self.done {
                    sp(tr!("✓ done", "✓ fatto"), st(OK))
                } else if i == self.done && alive {
                    sp(format!("{} {}", spin(), tr!("in progress", "in corso")), bold(WARN))
                } else if i == self.done {
                    sp(tr!("✖ failed", "✖ fallito"), bold(ERR))
                } else {
                    sp(tr!("○ waiting", "○ in attesa"), st(DIM))
                };
                let label = pick(*label);
                Line::from(vec![sp(format!("{label:<w$}  "), st(if i <= self.done { FG } else { DIM })), state])
            })
            .collect();
        let frac = self.done as f64 / STEPS.len() as f64;
        t.push(Line::default());
        t.push(Line::from([bar(frac, 30, LOAD).to_vec(), vec![sp(format!(" {:.0}%", frac * 100.0), st(FG))]].concat()));
        // lit while loading, red if it never got there, quiet once ready
        let border = if self.url.is_some() {
            DIM
        } else if alive {
            LOAD
        } else {
            ERR
        };
        Paragraph::new(t).block(block(tr!(" startup ", " avvio ").into(), bold(LOAD), border))
    }

    fn slots(&self) -> Paragraph<'static> {
        let w = format!("slot {}", self.n_slots.max(self.m.slots.len()).saturating_sub(1)).len();
        let label = |i: usize| format!("{:<w$} ", format!("slot {i}"));
        let t: Vec<Line> = if !self.m.slots.is_empty() {
            // from /slots: how full each slot's context is
            let row = |s: &server::Slot| {
                let frac = s.used as f64 / s.n_ctx.max(1) as f64;
                let (state, style) = if s.busy {
                    (format!(" {} {}/{} tok", spin(), s.used, s.n_ctx), bold(WARN))
                } else {
                    (tr!(" ○ free", " ○ libero").into(), st(DIM))
                };
                let head = sp(label(s.id), st(if s.busy { FG } else { DIM }));
                Line::from([vec![head], bar(frac, 12, SLOT).to_vec(), vec![sp(state, style)]].concat())
            };
            self.m.slots.iter().map(row).collect()
        } else if self.n_slots == 0 {
            vec![Line::from(sp("—", st(DIM)))]
        } else {
            (0..self.n_slots)
                .map(|i| {
                    Line::from(match self.busy.get(&i) {
                        Some((task, since)) => [
                            vec![sp(label(i), st(FG))],
                            bar(1.0, 12, SLOT).to_vec(),
                            vec![sp(
                                format!(" {} task {task} · {:.0}s", spin(), since.elapsed().as_secs_f64()),
                                bold(WARN),
                            )],
                        ]
                        .concat(),
                        None => [
                            vec![sp(label(i), st(DIM))],
                            bar(0.0, 12, SLOT).to_vec(),
                            vec![sp(tr!(" ○ free", " ○ libero"), st(DIM))],
                        ]
                        .concat(),
                    })
                })
                .collect()
        };
        let n_ctx = self.m.slots.first().map_or(self.n_ctx, |s| s.n_ctx);
        let ctx = if n_ctx > 0 { n_ctx.to_string() } else { "…".into() };
        let busy = !self.busy.is_empty() || self.m.slots.iter().any(|s| s.busy);
        Paragraph::new(t).block(block(format!(" slot · ctx {ctx} "), bold(SLOT), if busy { SLOT } else { DIM }))
    }

    fn throughput(&self) -> Paragraph<'static> {
        let hist = &self.tg_hist;
        let avg = if hist.is_empty() { 0.0 } else { hist.iter().sum::<f64>() / hist.len() as f64 };
        let s = spark(hist);
        let row = |label: &str, rate: f64, color: u32, tot: u64| {
            Line::from(vec![
                sp(format!("{label:<11}  "), st(DIM)),
                sp(format!("{rate:8.1} tok/s"), bold(color)),
                sp(format!("  tot {tot} tok"), st(FG)),
            ])
        };
        let t = vec![
            row("prompt", self.last_pp, SRV, self.tok_prompt),
            row(tr!("generation", "generazione"), self.last_tg, SLOT, self.tok_gen),
            Line::from(vec![
                sp("gen tok/s  ", st(DIM)),
                sp(if s.is_empty() { "—".into() } else { s }, st(SLOT)),
                sp(trf!("  average {avg:.1}", "  media {avg:.1}"), st(FG)),
            ]),
        ];
        let border = if self.requests > 0 { SRV } else { DIM };
        Paragraph::new(t).block(block(
            tr!(" speed · last request ", " velocità · ultima richiesta ").into(),
            bold(SRV),
            border,
        ))
    }

    /// The LIVE panel: HTTP state and queue, generation speed now, GPU memory.
    fn live_lines(&self) -> Vec<Line<'static>> {
        let m = &self.m;
        let k = |s: &str| sp(format!("{s:<10}"), st(DIM));
        let prom = |n: &str| m.prom.get(n).copied().unwrap_or(0.0);
        let health = match m.health.as_str() {
            "" if self.exit_code.is_some() => sp("—", st(DIM)),
            "" => sp(tr!("no answer", "nessuna risposta"), st(WARN)),
            "ok" => sp("ok", bold(OK)),
            h => sp(h.to_string(), st(WARN)),
        };
        let queued = prom("requests_deferred");
        let mut t = vec![if m.prom.is_empty() {
            Line::from(vec![k("http"), health, sp(tr!("  · /metrics off", "  · /metrics non attivo"), st(DIM))])
        } else {
            Line::from(vec![
                k("http"),
                health,
                sp(trf!("  · {:.0} running · ", "  · {:.0} in corso · ", prom("requests_processing")), st(FG)),
                sp(trf!("{queued:.0} queued", "{queued:.0} in coda"), st(if queued > 0.0 { WARN } else { FG })),
            ])
        }];
        let s = spark(&self.live);
        let now = self.live.back().copied().unwrap_or(0.0);
        t.push(Line::from(vec![
            k("gen live"),
            sp(if s.is_empty() { "—".into() } else { s }, st(SLOT)),
            sp(format!(" {now:.1} tok/s"), bold(SLOT)),
        ]));
        if !m.prom.is_empty() {
            // the server's own "average" gauges reset at every /metrics read: use the counters
            let rate = |tok: &str, secs: &str| prom(tok) / prom(secs).max(1e-9);
            let avg = format!(
                "pp {:.1} · tg {:.1} tok/s",
                rate("prompt_tokens_total", "prompt_seconds_total"),
                rate("tokens_predicted_total", "tokens_predicted_seconds_total")
            );
            t.push(Line::from(vec![k(tr!("averages", "medie")), sp(avg, st(FG))]));
        }
        for g in &m.gpus {
            let mut l = vec![k(&clip(&g.name.replace("NVIDIA GeForce ", ""), 9))];
            l.extend(bar(g.used as f64 / g.total.max(1) as f64, 10, LOAD));
            l.push(sp(format!(" {}/{} MiB", g.used, g.total), st(FG)));
            t.push(Line::from(l));
            // its own line, the panel is narrow; a GPU lent over RPC says whose it is
            let mut detail = g.load();
            if !g.host.is_empty() {
                detail = if detail.is_empty() {
                    trf!("on {}", "su {}", g.host)
                } else {
                    trf!("on {} · {detail}", "su {} · {detail}", g.host)
                };
            }
            if !detail.is_empty() {
                t.push(Line::from(vec![k(""), sp(detail, st(DIM))]));
            }
        }
        if let Some(v) = m.vram {
            t.push(Line::from(vec![k("VRAM srv"), sp(format!("{v} MiB"), bold(LOAD))]));
        }
        t
    }

    fn sidebar(&self) -> Vec<Line<'static>> {
        let (info, up) = (&self.info, self.uptime());
        let mut t = vec![];
        let sec =
            |t: &mut Vec<Line<'static>>, name: &str| t.push(Line::from(vec![sp("◇ ", st(FAINT)), sp(name, bold(DIM))]));
        let kv = |t: &mut Vec<Line<'static>>, k: &str, v: &str, style: Style| {
            t.push(Line::from(vec![
                sp("│ ", st(LINE)),
                sp(format!("{k:<10}"), st(DIM)),
                sp(clip(v, SIDE_W as usize - 16), style),
            ]))
        };
        let full = |t: &mut Vec<Line<'static>>, v: &str| {
            let n = SIDE_W as usize - 6; // too long: keep the end, it's the distinctive part of a file name
            let v = if len(v) <= n {
                v.to_string()
            } else {
                format!("…{}", v.chars().skip(len(v) + 1 - n).collect::<String>())
            };
            t.push(Line::from(vec![sp("│ ", st(LINE)), sp(v, st(FG))]))
        };
        sec(&mut t, tr!("model", "modello"));
        kv(&mut t, "alias", &info.alias, bold(FG));
        full(&mut t, fname(&info.model));
        if !info.mmproj.is_empty() {
            full(&mut t, &format!("+ {}", fname(&info.mmproj)));
        }
        sec(&mut t, "llama.cpp");
        kv(&mut t, "install", &info.install, st(FG));
        kv(&mut t, "backend", &format!("{} · {}", info.backend, info.version.split(" ·").next().unwrap_or("")), st(FG));
        kv(&mut t, "endpoint", &info.endpoint, st(FG));
        sec(&mut t, tr!("parameters", "parametri"));
        for (k, v) in &info.settings {
            kv(&mut t, k, v, st(FG));
        }
        kv(&mut t, "uptime", &format!("{:02}:{:02}:{:02}", up / 3600, up % 3600 / 60, up % 60), st(FG));
        sec(&mut t, tr!("state", "stato"));
        let spinning = self.exit_code.is_none() && self.url.is_none();
        let status = if spinning { format!("{} {}", spin(), self.status) } else { self.status.clone() };
        t.push(Line::from(vec![
            sp("│ ", st(LINE)),
            sp(clip(&status, SIDE_W as usize - 6), bold(tone_color(self.status_tone))),
        ]));
        sec(&mut t, tr!("session", "sessione"));
        kv(&mut t, tr!("requests", "richieste"), &self.requests.to_string(), bold(OK));
        kv(&mut t, "token", &format!("{}+{}", self.tok_prompt, self.tok_gen), st(FG));
        kv(&mut t, "warning", &self.warns.to_string(), st(if self.warns > 0 { WARN } else { FG }));
        kv(&mut t, tr!("errors", "errori"), &self.errors.to_string(), if self.errors > 0 { bold(ERR) } else { st(FG) });
        t
    }

    /// The line on top: how the server is, which one, where it answers; its counters on the right.
    fn status_line(&self, w: u16) -> Line<'static> {
        let (word, tone) = self.state();
        let color = tone_color(tone);
        let loading = self.exit_code.is_none() && self.url.is_none();
        let dot = if loading { spin().to_string() } else { "●".into() };
        let mut left = vec![
            sp(format!("{dot} {word}"), bold(color)),
            sp("   ", st(FG)),
            sp(self.info.alias.clone(), bold(WOOL)),
            sp(self.on_host(), bold(CYAN)),
        ];
        let address = self.url.clone().unwrap_or_else(|| self.info.endpoint.clone());
        if !address.is_empty() {
            left.push(sp(format!("   {address}"), st(DIM)));
        }
        let up = self.uptime();
        let busy = self.busy.len().max(self.m.slots.iter().filter(|s| s.busy).count());
        let mut right = vec![
            sp("slot ", st(DIM)),
            sp(format!("{busy}/{}", self.n_slots.max(self.m.slots.len())), st(FG)),
            sp(tr!("   requests ", "   richieste "), st(DIM)),
            sp(self.requests.to_string(), st(FG)),
        ];
        if self.errors > 0 {
            right.push(sp(tr!("   errors ", "   errori "), st(DIM)));
            right.push(sp(self.errors.to_string(), bold(ERR)));
        }
        right.push(sp("   uptime ", st(DIM)));
        right.push(sp(format!("{:02}:{:02}:{:02}", up / 3600, up % 3600 / 60, up % 60), st(FG)));
        let used: usize = left.iter().chain(&right).map(|s| len(&s.content)).sum();
        if used < w as usize {
            left.push(sp(" ".repeat(w as usize - used), st(FG)));
            left.extend(right);
        }
        Line::from(left)
    }

    /// " su <host>" for a server on another computer, else "".
    fn on_host(&self) -> String {
        if self.info.host.is_empty() { String::new() } else { trf!(" on {}", " su {}", self.info.host) }
    }

    /// Log view input shared by the dashboards: wheel over `area` (the log panel), PgUp/PgDn,
    /// Home/End, p, f and the answer to the "search" prompt (the screen opens it on '/').
    /// true = handled.
    pub(crate) fn log_event(&mut self, ev: &Ev, area: Rect) -> bool {
        let page = area.height.saturating_sub(2).max(1) as i32;
        if let Some((d, p)) = wheel(ev) {
            if area.contains(p) {
                self.scroll(-d * 3);
            }
            return area.contains(p);
        }
        if let Ev::Answer("search", Answer::Text(t)) = ev {
            self.search = t.to_lowercase();
            self.scroll = 0;
            return true;
        }
        match key(ev) {
            Some(KeyCode::PageUp) => self.scroll(page),
            Some(KeyCode::PageDown) => self.scroll(-page),
            Some(KeyCode::Home) => self.scroll(i32::MAX / 2),
            Some(KeyCode::End) => self.follow(),
            Some(KeyCode::Char('p')) => {
                if self.paused {
                    self.follow()
                } else {
                    self.paused = true
                }
            }
            Some(KeyCode::Char('f')) => {
                self.only_warn = !self.only_warn;
                self.scroll = 0;
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn log_panel(&self, area: Rect) -> Paragraph<'static> {
        let n = (area.height as usize).saturating_sub(2).max(1);
        let shown: Vec<&LogLine> = self.lines.iter().filter(|l| self.shown(l)).collect();
        let back = self.scroll.min(shown.len().saturating_sub(n));
        let skip = shown.len().saturating_sub(n + back);
        let lines: Vec<Line> = shown.iter().skip(skip).take(n).map(|l| log_line(l)).collect();
        let rel = self.log_path.strip_prefix(&*BASE).unwrap_or(&self.log_path).display().to_string();
        let empty = if self.lines.is_empty() {
            "—"
        } else {
            tr!("no lines match the filter", "nessuna riga corrisponde al filtro")
        };
        let body = if lines.is_empty() { vec![Line::from(sp(empty, st(DIM)))] } else { lines };
        let mut tags = String::new();
        if self.only_warn {
            tags += tr!("· warnings/errors only ", "· solo warning/errori ");
        }
        if !self.search.is_empty() {
            tags += &format!("· “{}” ", self.search);
        }
        if self.paused {
            tags += tr!("· ‖ paused ", "· ‖ pausa ");
        }
        if back > 0 {
            tags += &trf!("· ↑ {back} lines ", "· ↑ {back} righe ");
        }
        let held = back > 0 || self.paused;
        // what the colour of a line's source means, on the right of the border
        let mut legend = vec![];
        let labels = [
            (SRV, "server"),
            (SLOT, tr!("requests", "richieste")),
            (LOAD, tr!("model", "modello")),
            (SIDE, tr!("other", "altro")),
        ];
        for (color, label) in labels {
            legend.push(sp(" ■ ", st(color)));
            legend.push(sp(label, st(DIM)));
        }
        legend.push(sp(" ", st(DIM)));
        let title = trf!(" server log · {rel} {tags}", " log del server · {rel} {tags}");
        let mut blk = block(title.clone(), bold(FG), if held { CYAN } else { DIM });
        let legend = Line::from(legend);
        let room = (area.width as usize).saturating_sub(len(&title) + 4); // corners and a gap
        if legend.width() <= room {
            blk = blk.title(legend.right_aligned());
        }
        Paragraph::new(body).block(blk)
    }

    /// Draw into `area`; returns the log panel's rect (for wheel scrolling) and, with `split`,
    /// the rect beside it (for the test prompt).
    pub fn render(&self, f: &mut Frame, area: Rect, split: bool) -> (Rect, Rect) {
        let side = self.sidebar();
        let live = self.live_lines();
        let body_h = side.len() as u16 + 2;
        let [status, _, body, log] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(body_h),
            Constraint::Min(5),
        ])
        .areas(area);
        let [left, right] = Layout::horizontal([Constraint::Length(SIDE_W), Constraint::Fill(1)]).areas(body);
        let bottom_h = live.len().max(3) as u16 + 2;
        let [top, bottom] = Layout::vertical([Constraint::Fill(1), Constraint::Length(bottom_h)]).areas(right);
        let [start, slots] = Layout::horizontal([Constraint::Fill(1); 2]).areas(top);
        let [thr, met] = Layout::horizontal([Constraint::Fill(1); 2]).areas(bottom);
        let [log, extra] =
            if split { Layout::horizontal([Constraint::Fill(1); 2]).areas(log) } else { [log, Rect::default()] };
        f.render_widget(Paragraph::new(self.status_line(status.width)), status);
        f.render_widget(Paragraph::new(side).block(panel("server", FG)), left);
        f.render_widget(self.startup(), start);
        f.render_widget(self.slots(), slots);
        f.render_widget(self.throughput(), thr);
        let border = if self.m.prom.is_empty() { DIM } else { CYAN };
        f.render_widget(Paragraph::new(live).block(block(" live · /metrics /slots ".into(), bold(CYAN), border)), met);
        f.render_widget(self.log_panel(log), log);
        (log, extra)
    }
}

// -- the screen of one server ----------------------------------------------------------------

/// Test prompt sent from the dashboard, its streamed answer and speed.
pub(crate) struct Test {
    prompt: String,
    out: String,
    tokens: u64,
    t0: Instant,
    end: Option<Result<(u64, f64), String>>,
    task: Task<Chunk>,
}

impl Test {
    /// `model`: the router's model to ask ("" = a single-model server).
    pub(crate) fn start(s: &Server, model: &str, prompt: String) -> Self {
        let (base, key, m, p) = (s.base.clone(), s.api_key.clone(), model.to_string(), prompt.clone());
        let task = Task::spawn(move |tx| server::chat(&base, &key, &m, &p, &tx));
        Self { prompt, out: String::new(), tokens: 0, t0: Instant::now(), end: None, task }
    }

    pub(crate) fn poll(&mut self) {
        for c in self.task.poll() {
            match c {
                Chunk::Text(t) => {
                    self.out += &t;
                    self.tokens += 1;
                }
                Chunk::Done(n, tps) => self.end = Some(Ok((n, tps))),
                Chunk::Err(e) => self.end = Some(Err(e)),
            }
        }
        if self.task.done && self.end.is_none() {
            self.end = Some(Err(tr!("interrupted", "interrotto").into()));
        }
    }

    pub(crate) fn draw(&self, f: &mut Frame, area: Rect) {
        let mut t = vec![Line::from(sp(format!("› {}", self.prompt), bold(CYAN))), Line::default()];
        t.extend(self.out.split('\n').map(|l| Line::from(sp(l.to_string(), st(FG)))));
        t.push(Line::default());
        t.push(match &self.end {
            None => {
                let rate = self.tokens as f64 / self.t0.elapsed().as_secs_f64().max(1e-3);
                Line::from(sp(
                    trf!("{} {} tokens · {rate:.1} tok/s", "{} {} token · {rate:.1} tok/s", spin(), self.tokens),
                    bold(WARN),
                ))
            }
            Some(Ok((n, tps))) => Line::from(sp(
                trf!("✓ {n} tokens · {tps:.1} tok/s · t = try again", "✓ {n} token · {tps:.1} tok/s · t = nuova prova"),
                bold(OK),
            )),
            Some(Err(e)) => Line::from(sp(format!("✖ {e}"), bold(ERR))),
        });
        let inner = (area.width.saturating_sub(4), area.height.saturating_sub(2));
        let over = wrapped(&t, inner.0).saturating_sub(inner.1); // keep the end in view
        let title = tr!(" try · /v1/chat/completions · esc closes ", " prova · /v1/chat/completions · esc chiude ");
        let blk = block(title.into(), bold(CYAN), CYAN);
        f.render_widget(Paragraph::new(t).wrap(Wrap { trim: false }).scroll((over, 0)).block(blk), area);
    }
}

/// One server's dashboard. s / Ctrl+C = graceful stop (twice = kill); b = back, the server keeps
/// running; Esc asks, stops and goes back; once it's down Esc goes back, m to the menu.
pub struct Live {
    id: u64,     // the server's Server::id
    leave: bool, // go back as soon as the server is down
    log_area: Rect,
    test: Option<Test>,
}

impl Live {
    /// Start `launch` (with the links to the hosts whose GPUs it uses) and register it in
    /// `ctx.servers`.
    pub fn start(ctx: &mut Ctx, launch: &Launch, rpc: Vec<RpcLink>) -> Result<Self, String> {
        let s = Server::start(launch, rpc)?;
        let id = s.id;
        ctx.servers.push(s);
        Ok(Self::attach(id))
    }

    /// The dashboard of a server already in `ctx.servers` (by `Server::id`).
    pub fn attach(id: u64) -> Self {
        Self { id, leave: false, log_area: Rect::default(), test: None }
    }

    fn idx(&self, ctx: &Ctx) -> Option<usize> {
        ctx.servers.iter().position(|s| s.id == self.id)
    }

    fn forget(&self, ctx: &mut Ctx) {
        ctx.servers.retain(|s| s.id != self.id);
    }
}

/// The "search the log" question of the dashboards ('/'), starting from the current filter.
pub(crate) fn log_filter_prompt(current: &str) -> Modal {
    let hint = tr!("text to look for (empty = everything)", "testo da cercare (vuoto = tutto)");
    Modal::prompt(tr!("filter the log", "filtra il log"), hint, current)
}

/// Back from a running server's dashboard, leaving it running (b).
pub(crate) fn background(ctx: &mut Ctx, i: usize) -> Act {
    let msg = trf!(
        "{} keeps running: menu › running servers",
        "{} resta attivo: menu › server attivi",
        ctx.servers[i].dash.alias()
    );
    ctx.toast(msg, OK);
    Act::Pop
}

/// Copy `text`: the system clipboard tool, else the terminal (OSC 52, also over ssh).
pub(crate) fn copy(ctx: &mut Ctx, text: &str) {
    let shown = clip(text.lines().next().unwrap_or(""), 60);
    // over ssh a clipboard tool would fill this machine's clipboard: the terminal reaches the user's
    if !over_ssh() && server::clipboard(text) {
        ctx.toast(trf!("✓ copied: {shown}", "✓ copiato: {shown}"), OK);
    } else {
        let mut out = std::io::stdout();
        let _ = write!(out, "\x1b]52;c;{}\x07", server::base64(text.as_bytes()));
        let _ = out.flush();
        ctx.toast(trf!("copied through the terminal (OSC 52): {shown}", "copiato via terminale (OSC 52): {shown}"), OK);
    }
}

/// Open `url` in the browser. Over ssh that browser would be on this machine: copy the address
/// and explain how to reach it from the user's computer.
pub(crate) fn open(ctx: &mut Ctx, url: &str) {
    if !over_ssh() {
        match server::open_url(url) {
            Ok(()) => ctx.toast(trf!("opening {} in the browser", "apro {} nel browser", clip(url, 60)), OK),
            Err(e) => {
                ctx.error(trf!("can't open the browser: {e} · {url}", "impossibile aprire il browser: {e} · {url}"))
            }
        }
        return;
    }
    copy(ctx, url);
    let first = tr!(
        "the browser would open on this machine: I copied the address.",
        "il browser si aprirebbe su questa macchina: ho copiato l'indirizzo."
    );
    let mut body = vec![Line::from(sp(first, st(FG)))];
    body.push(Line::default());
    match server::local_address(url) {
        Some((host, port)) => {
            let connection = std::env::var("SSH_CONNECTION").unwrap_or_default();
            let user = std::env::var("USER").unwrap_or_default();
            let how = tr!(
                "from your computer open a tunnel, in another terminal:",
                "dal tuo computer apri un tunnel, in un altro terminale:"
            );
            body.push(Line::from(sp(how, st(DIM))));
            body.push(Line::from(sp(server::tunnel_command(host, port, &connection, &user), bold(CYAN))));
            body.push(Line::from(sp(
                trf!("then open http://localhost:{port}", "poi apri http://localhost:{port}"),
                st(DIM),
            )));
        }
        None => body.push(Line::from(sp(
            trf!("open it in your computer's browser: {url}", "aprilo nel browser del tuo computer: {url}"),
            st(DIM),
        ))),
    }
    ctx.ask("info", Modal::info(tr!("connected over SSH", "collegato via SSH"), CYAN, body));
}

impl Screen for Live {
    fn title(&self) -> String {
        "server".into()
    }

    fn keys(&self, ctx: &Ctx) -> Vec<Key> {
        let Some(s) = self.idx(ctx).map(|i| &ctx.servers[i]) else { return vec![] };
        let mut k = if s.running() {
            vec![
                (KeyCode::Char('s'), "s", if s.stops == 0 { tr!("stop", "ferma") } else { "kill" }),
                (KeyCode::Char('b'), "b", "background"),
                (KeyCode::Char('t'), "t", tr!("try", "prova")),
                (KeyCode::Char('o'), "o", "browser"),
                (KeyCode::Char('c'), "c", tr!("copy URL", "copia URL")),
            ]
        } else {
            vec![(KeyCode::Esc, "esc", tr!("back", "indietro")), (KeyCode::Char('m'), "m", "menu")]
        };
        k.extend([
            (KeyCode::Char('f'), "f", if s.dash.only_warn { tr!("all", "tutto") } else { "warning" }),
            (KeyCode::Char('/'), "/", tr!("search", "cerca")),
            (KeyCode::Char('p'), "p", if s.dash.paused { tr!("resume", "riprendi") } else { tr!("pause", "pausa") }),
            (KeyCode::PageUp, tr!("pgup", "pgsu"), tr!("scroll", "scorri")),
        ]);
        if s.running() {
            let esc = if self.test.is_some() {
                tr!("close the try", "chiudi prova")
            } else if s.host().is_some() {
                tr!("back", "indietro") // it stays on its host
            } else {
                tr!("quit", "esci")
            };
            k.push((KeyCode::Esc, "esc", esc));
        }
        k
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let Some(i) = self.idx(ctx) else { return };
        let (log, extra) = ctx.servers[i].dash.render(f, area, self.test.is_some());
        self.log_area = log;
        if let Some(t) = &self.test {
            t.draw(f, extra);
        }
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        let Some(i) = self.idx(ctx) else { return Act::Pop };
        let running = ctx.servers[i].running();
        let s = &mut ctx.servers[i];
        if s.dash.log_event(ev, self.log_area) {
            return Act::None;
        }
        let ctrl_c =
            matches!(ev, Ev::Key(k) if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL));
        match ev {
            Ev::Answer("leave", Answer::Yes) => {
                self.leave = true;
                if s.stops == 0 {
                    s.stop();
                }
                return Act::None;
            }
            Ev::Answer("prompt", Answer::Text(t)) if !t.is_empty() => {
                self.test = Some(Test::start(s, "", t.clone()));
                return Act::None;
            }
            Ev::Answer(..) => return Act::None,
            _ if ctrl_c && running => {
                s.stop();
                return Act::None;
            }
            _ => {}
        }
        match key(ev) {
            Some(KeyCode::Up) => s.dash.scroll(1),
            Some(KeyCode::Down) => s.dash.scroll(-1),
            Some(KeyCode::Char('/')) => {
                let cur = s.dash.search.clone();
                ctx.ask("search", log_filter_prompt(&cur));
            }
            Some(KeyCode::Char('s')) if running => s.stop(),
            // a server on another computer: leaving its dashboard never stops it
            Some(KeyCode::Char('b')) if running => return background(ctx, i),
            Some(KeyCode::Esc | KeyCode::Char('q')) if running && self.test.is_none() && s.host().is_some() => {
                return background(ctx, i);
            }
            Some(KeyCode::Char('t')) if running => {
                let hint = tr!("streamed answer beside the log", "risposta in streaming accanto al log");
                ctx.ask("prompt", Modal::prompt(tr!("test prompt", "prompt di prova"), hint, ""))
            }
            Some(KeyCode::Char('o')) if running => {
                let url = s.base.clone();
                open(ctx, &url);
            }
            Some(KeyCode::Char('c')) if running => {
                let url = format!("{}/v1", s.base);
                copy(ctx, &url);
            }
            Some(KeyCode::Esc) if self.test.is_some() => self.test = None,
            Some(KeyCode::Esc | KeyCode::Char('q')) if running => {
                ctx.ask(
                    "leave",
                    Modal::ask(tr!("stop the server and go back?", "fermo il server e torno indietro?"), true),
                );
            }
            Some(KeyCode::Esc | KeyCode::Char('q')) => {
                self.forget(ctx);
                return Act::Pop;
            }
            Some(KeyCode::Char('m')) if !running => {
                self.forget(ctx);
                return Act::Home;
            }
            _ => return Act::Pass,
        }
        Act::None
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if let Some(t) = self.test.as_mut() {
            t.poll();
        }
        let Some(i) = self.idx(ctx) else { return Act::Pop };
        if self.leave && !ctx.servers[i].running() {
            self.forget(ctx);
            return Act::Pop;
        }
        Act::None
    }
}

// -- running servers ----------------------------------------------------------------------------

/// The dashboard of server `s` (already in `ctx.servers`): a router's, or a single model's.
pub(crate) fn screen_of(s: &Server) -> Box<dyn Screen> {
    if s.dash.is_router() {
        Box::new(crate::tui::router::RouterLive::attach(s.id))
    } else {
        Box::new(Live::attach(s.id))
    }
}

/// The servers Corral runs (or re-adopted): open the dashboard, stop, keep after exit.
pub struct Servers {
    list: List,
}

impl Servers {
    pub fn new() -> Self {
        Self { list: List::new(0) }
    }
}

impl Screen for Servers {
    fn title(&self) -> String {
        tr!("running servers", "server attivi").into()
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::Enter, tr!("enter", "invio"), "dashboard"),
            (KeyCode::Char('s'), "s", tr!("stop", "ferma")),
            (KeyCode::Char('l'), "l", tr!("keep running on quit", "lascia attivo all'uscita")),
            (KeyCode::Char('x'), "x", tr!("clear the ended", "togli i terminati")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        if ctx.servers.is_empty() {
            let t = vec![
                Line::from(sp(tr!("no servers running", "nessun server in esecuzione"), st(WARN))),
                Line::from(sp(
                    tr!(
                        "start one from «start server»; in the dashboard b leaves it in the background",
                        "avviane uno da «avvia server»; nella dashboard b lo lascia in background"
                    ),
                    st(DIM),
                )),
                Line::from(sp(
                    tr!(
                        "other computers' ones link in from «remote hosts»",
                        "quelli di altri computer si collegano da «host remoti»"
                    ),
                    st(DIM),
                )),
            ];
            f.render_widget(Paragraph::new(t), area);
            return;
        }
        let rows = ctx
            .servers
            .iter()
            .map(|s| {
                let d = &s.dash;
                let (state, tone) = d.state();
                let color = tone_color(tone);
                let up = d.uptime();
                let on_exit = match s.host() {
                    Some(_) => sp(tr!("stays (it's on the host)", "resta (è sull'host)"), st(DIM)),
                    None if s.keep => sp(tr!("keeps running", "resta attivo"), bold(WARN)),
                    None if s.uses_rpc() => {
                        sp(tr!("stops (uses other hosts' GPUs)", "si ferma (usa GPU di altri host)"), st(DIM))
                    }
                    None => sp(tr!("stops", "si ferma"), st(DIM)),
                };
                vec![
                    sp(d.alias().to_string(), bold(FG)),
                    sp(
                        s.host().unwrap_or(tr!("local", "locale")).to_string(),
                        st(if s.host().is_some() { CYAN } else { DIM }),
                    ),
                    cell(d.endpoint().to_string()),
                    sp(state, bold(color)),
                    cell(format!("{:02}:{:02}:{:02}", up / 3600, up % 3600 / 60, up % 60)),
                    cell(d.requests.to_string()),
                    cell(format!("{:.1}", d.live.back().copied().unwrap_or(0.0))),
                    cell(s.pid.to_string()),
                    on_exit,
                ]
            })
            .collect();
        let head = [
            "alias",
            "host",
            "endpoint",
            tr!("state", "stato"),
            "uptime",
            tr!("requests", "richieste"),
            "gen tok/s",
            "pid",
            tr!("when Corral quits", "all'uscita di Corral"),
        ];
        self.list.draw(f, area, &head, rows, ctx);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if let Some(Hit::Open(i)) = self.list.on(ev)
            && let Some(s) = ctx.servers.get(i)
        {
            return Act::Push(screen_of(s));
        }
        let sel = self.list.sel;
        match key(ev) {
            Some(KeyCode::Char('s')) if sel < ctx.servers.len() => ctx.servers[sel].stop(),
            Some(KeyCode::Char('l')) if sel < ctx.servers.len() && ctx.servers[sel].host().is_some() => {
                ctx.toast(
                    tr!(
                        "it's on another computer: quitting Corral only closes the tunnel",
                        "è su un altro computer: uscire da Corral chiude solo il tunnel"
                    ),
                    OK,
                );
            }
            Some(KeyCode::Char('l')) if sel < ctx.servers.len() && ctx.servers[sel].uses_rpc() => {
                ctx.toast(
                    tr!(
                        "it uses other hosts' GPUs: the links end with Corral, and the server with them",
                        "usa GPU di altri host: i collegamenti finiscono con Corral, e il server con loro"
                    ),
                    WARN,
                );
            }
            Some(KeyCode::Char('l')) if sel < ctx.servers.len() => {
                let s = &mut ctx.servers[sel];
                s.set_keep(!s.keep);
            }
            Some(KeyCode::Char('x')) => ctx.servers.retain(|s| s.running()),
            _ => return Act::Pass,
        }
        Act::None
    }
}
