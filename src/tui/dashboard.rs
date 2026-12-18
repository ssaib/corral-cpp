//! The dashboard of a running llama-server: startup steps, slots, speeds, live metrics, a
//! filterable coloured log and a test prompt. `Dashboard` (see `crate::dashboard`) is what the
//! server is doing; here it's drawn: a two-line summary over the log, or every panel (d). `Live`
//! is the screen of one `server::Server` (a `ServerView`), `Servers` lists the running ones.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::LazyLock;
use std::time::Instant;

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use super::view::ServerView;
use super::widgets::{Hit, List, Modal, ScrollView, animate, bar, block, hms, key, panel, wrapped};
use super::{Act, Answer, Ctx, Ev, Key, Screen, Task};
use crate::common::*;
use crate::dashboard::{Dashboard, LogLine, STEPS, Tone};
use crate::lang::pick;
use crate::remote::RpcLink;
use crate::server::{self, Chunk, Launch, Server};

const SIDE_W: u16 = 34;
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn spin() -> char {
    animate();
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
        kv(&mut t, "uptime", &hms(up), st(FG));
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
    fn status_line(&self, w: u16, note: Option<Span<'static>>) -> Line<'static> {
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
        left.extend(note);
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
        right.push(sp(hms(up), st(FG)));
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

    /// The compact view: what the panels say, in three lines (d shows them all).
    fn summary(&self) -> Vec<Line<'static>> {
        let (info, m) = (&self.info, &self.m);
        let k = |s: &str| sp(format!("{s:<10}"), st(DIM));
        let mut model = vec![k(tr!("model", "modello")), sp(fname(&info.model).to_string(), bold(FG))];
        if !info.mmproj.is_empty() {
            model.push(sp(format!(" + {}", fname(&info.mmproj)), st(FG)));
        }
        let version = info.version.split(" ·").next().unwrap_or("");
        let build: Vec<&str> =
            [info.install.as_str(), &info.backend, version].into_iter().filter(|s| !s.is_empty()).collect();
        if !build.is_empty() {
            model.push(sp(format!("  ·  {}", build.join(" · ")), st(DIM)));
        }
        let params: Vec<String> = info.settings.iter().map(|(k, v)| format!("{k} {v}")).collect();
        let params = Line::from(vec![k(tr!("parameters", "parametri")), sp(params.join(" · "), st(FG))]);
        let never_ready = self.url.is_none() && m.health != "ok";
        let third = if never_ready {
            // still loading, or it never got there
            let step = STEPS.get(self.done).map_or("", |s| pick(s.0));
            let frac = self.done as f64 / STEPS.len() as f64;
            let mut l = vec![k(tr!("startup", "avvio"))];
            if self.exit_code.is_none() {
                l.push(sp(format!("{} {step}  ", spin()), bold(WARN)));
                l.extend(bar(frac, 16, LOAD));
                l.push(sp(format!(" {}/{}", self.done, STEPS.len()), st(FG)));
            } else {
                l.push(sp(trf!("✖ failed: {step}", "✖ fallito: {step}"), bold(ERR)));
            }
            Line::from(l)
        } else {
            let busy = self.busy.len().max(m.slots.iter().filter(|s| s.busy).count());
            let slots = self.n_slots.max(m.slots.len());
            let mut l = vec![k("slot")];
            l.extend(bar(busy as f64 / slots.max(1) as f64, 8, SLOT));
            l.push(sp(format!(" {busy}/{slots}"), st(FG)));
            let live = spark(&self.live);
            let tail: String = live.chars().skip(live.chars().count().saturating_sub(12)).collect();
            let now = self.live.back().copied().unwrap_or(0.0);
            l.push(sp("  ·  gen ", st(DIM)));
            l.push(sp(tail, st(SLOT)));
            l.push(sp(format!(" {now:.1} tok/s"), bold(SLOT)));
            if self.requests > 0 {
                let last = trf!(
                    "  ·  last pp {:.0} · tg {:.1}",
                    "  ·  ultima pp {:.0} · tg {:.1}",
                    self.last_pp,
                    self.last_tg
                );
                l.push(sp(last, st(FG)));
            }
            let queued = m.prom.get("requests_deferred").copied().unwrap_or(0.0);
            if queued > 0.0 {
                l.push(sp(trf!("  ·  {queued:.0} queued", "  ·  {queued:.0} in coda"), bold(WARN)));
            }
            if let Some(v) = m.vram {
                l.push(sp(format!("  ·  VRAM {v} MiB"), st(LOAD)));
            } else if let Some(g) = m.gpus.first() {
                l.push(sp(format!("  ·  GPU {}/{} MiB", g.used, g.total), st(LOAD)));
            }
            if self.warns > 0 {
                l.push(sp(format!("  ·  ⚠ {}", self.warns), st(WARN)));
            }
            Line::from(l)
        };
        vec![Line::from(model), params, third]
    }

    /// Draw into `area` (with `details`, every panel; else the summary) and the log through `log`;
    /// with `split`, returns the rect beside the log (for the test prompt).
    pub(crate) fn render(
        &self,
        f: &mut Frame,
        area: Rect,
        view: (bool, bool, Option<Span<'static>>),
        log: &mut ScrollView,
    ) -> Rect {
        let (split, details, note) = view;
        let [status, body, log_area] = if details {
            let body_h = self.sidebar().len() as u16 + 3; // + the blank row above
            Layout::vertical([Constraint::Length(1), Constraint::Length(body_h), Constraint::Min(5)]).areas(area)
        } else {
            Layout::vertical([Constraint::Length(1), Constraint::Length(3), Constraint::Min(3)]).areas(area)
        };
        f.render_widget(Paragraph::new(self.status_line(status.width, note)), status);
        if details {
            let body = Rect { y: body.y + 1, height: body.height.saturating_sub(1), ..body };
            self.panels(f, body);
        } else {
            f.render_widget(Paragraph::new(self.summary()), body);
        }
        let [log_area, extra] = if split {
            Layout::horizontal([Constraint::Fill(1); 2]).areas(log_area)
        } else {
            [log_area, Rect::default()]
        };
        log_panel(f, log_area, self, log);
        extra
    }

    /// Every panel: the server on the left; startup, slots, speed and live metrics on the right.
    fn panels(&self, f: &mut Frame, body: Rect) {
        let live = self.live_lines();
        let [left, right] = Layout::horizontal([Constraint::Length(SIDE_W), Constraint::Fill(1)]).areas(body);
        let bottom_h = live.len().max(3) as u16 + 2;
        let [top, bottom] = Layout::vertical([Constraint::Fill(1), Constraint::Length(bottom_h)]).areas(right);
        let [start, slots] = Layout::horizontal([Constraint::Fill(1); 2]).areas(top);
        let [thr, met] = Layout::horizontal([Constraint::Fill(1); 2]).areas(bottom);
        f.render_widget(Paragraph::new(self.sidebar()).block(panel("server", FG)), left);
        f.render_widget(self.startup(), start);
        f.render_widget(self.slots(), slots);
        f.render_widget(self.throughput(), thr);
        let border = if self.m.prom.is_empty() { DIM } else { CYAN };
        f.render_widget(Paragraph::new(live).block(block(" live · /metrics /slots ".into(), bold(CYAN), border)), met);
    }
}

/// A server's log in `area`: the lines that pass the dashboard's filters, where `view` is.
pub(crate) fn log_panel(f: &mut Frame, area: Rect, d: &Dashboard, view: &mut ScrollView) {
    let shown: Vec<&LogLine> = d.lines.iter().filter(|l| d.shown(l)).collect();
    let inner = Rect {
        x: area.x + 2,
        y: area.y + 1,
        width: area.width.saturating_sub(4),
        height: area.height.saturating_sub(2),
    };
    let range = view.range(area, inner, shown.len());
    let lines: Vec<Line> = shown[range].iter().map(|l| log_line(l)).collect();
    let rel = d.log_path.strip_prefix(&*BASE).unwrap_or(&d.log_path).display().to_string();
    let empty =
        if d.lines.is_empty() { "—" } else { tr!("no lines match the filter", "nessuna riga corrisponde al filtro") };
    let body = if lines.is_empty() { vec![Line::from(sp(empty, st(DIM)))] } else { lines };
    let mut tags = String::new();
    if d.only_warn {
        tags += tr!("· warnings/errors only ", "· solo warning/errori ");
    }
    tags += &view.tags(shown.len());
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
    let mut blk = block(title.clone(), bold(FG), if view.held() { CYAN } else { DIM });
    let legend = Line::from(legend);
    let room = (area.width as usize).saturating_sub(len(&title) + 4); // corners and a gap
    if legend.width() <= room {
        blk = blk.title(legend.right_aligned());
    }
    f.render_widget(Paragraph::new(body).block(blk), area);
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

/// One server's dashboard (see `ServerView` for the keys it shares with the router's); d shows
/// every panel or the summary.
pub struct Live {
    view: ServerView,
    details: bool,
}

impl Live {
    /// Start `launch` (with the links to the hosts whose GPUs it uses) and register it in
    /// `ctx.servers`.
    pub fn start(ctx: &mut Ctx, launch: &Launch, rpc: Vec<RpcLink>) -> Result<Self, String> {
        let s = Server::start(launch, rpc)?;
        let live = Self::of(&s);
        ctx.servers.push(s);
        Ok(live)
    }

    pub fn of(s: &Server) -> Self {
        Self { view: ServerView::new(s.id, s.dash.alias()), details: false }
    }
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
        if self.view.name.is_empty() { "server".into() } else { self.view.name.clone() }
    }

    fn keys(&self, ctx: &Ctx) -> Vec<Key> {
        let d = if self.details { tr!("summary", "riassunto") } else { tr!("details", "dettagli") };
        self.view.keys(ctx, vec![(KeyCode::Char('d'), "d", d)])
    }

    fn more_keys(&self, ctx: &Ctx) -> Vec<Key> {
        let mut k = vec![(KeyCode::Up, "↑↓", tr!("scroll the log", "scorri il log"))];
        k.extend(self.view.more_keys(ctx));
        k
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let Some(s) = self.view.server(ctx) else { return };
        let view = (self.view.test.is_some(), self.details, quit_note(s));
        let extra = s.dash.render(f, area, view, &mut self.view.log);
        if let Some(t) = &self.view.test {
            t.draw(f, extra);
        }
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        let Some(i) = self.view.idx(ctx) else { return Act::Pop };
        if let Ev::Answer("prompt", Answer::Text(t)) = ev
            && !t.is_empty()
        {
            self.view.test = Some(Test::start(&ctx.servers[i], "", t.clone()));
            return Act::None;
        }
        if let Some(a) = self.view.on(ev, ctx) {
            return a;
        }
        let running = ctx.servers[i].running();
        match key(ev) {
            Some(KeyCode::Char('t')) if running => {
                let hint = tr!("streamed answer beside the log", "risposta in streaming accanto al log");
                ctx.ask("prompt", Modal::prompt(tr!("test prompt", "prompt di prova"), hint, ""))
            }
            Some(KeyCode::Char('d')) => self.details = !self.details,
            _ if matches!(ev, Ev::Answer(..)) => {}
            _ => return Act::Pass,
        }
        Act::None
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        self.view.tick(ctx)
    }
}

// -- running servers ----------------------------------------------------------------------------

/// The dashboard of server `s` (already in `ctx.servers`): a router's, or a single model's.
/// What quitting Corral does to it, when that isn't "it stops" (the dashboards' top line).
pub(crate) fn quit_note(s: &Server) -> Option<Span<'static>> {
    if !s.running() || s.host().is_some() {
        None // a host's server: the top line names the host
    } else if s.keep {
        Some(sp(tr!("   stays running on quit", "   resta attivo all'uscita"), st(WARN)))
    } else if !s.stops_on_quit() {
        Some(sp(tr!("   from another Corral", "   di un altro Corral"), st(CYAN)))
    } else {
        None
    }
}

pub(crate) fn screen_of(s: &Server) -> Box<dyn Screen> {
    if s.dash.is_router() { Box::new(crate::tui::router::RouterLive::of(s)) } else { Box::new(Live::of(s)) }
}

/// The servers Corral runs (or re-adopted): open the dashboard, stop, keep after exit.
pub struct Servers {
    list: List,
    target: u64, // the server the open stop question is about
}

impl Servers {
    pub fn new() -> Self {
        Self { list: List::new(0), target: 0 }
    }
}

/// Generated tokens per second now: a router's is the sum of its models'.
pub(crate) fn gen_rate(s: &Server) -> f64 {
    if s.dash.is_router() { s.dash.model_tps.values().sum() } else { s.dash.live.back().copied().unwrap_or(0.0) }
}

impl Screen for Servers {
    fn title(&self) -> String {
        tr!("running servers", "server attivi").into()
    }

    fn keys(&self, ctx: &Ctx) -> Vec<Key> {
        let mut k = vec![];
        if !ctx.servers.is_empty() {
            k.extend([
                (KeyCode::Enter, tr!("enter", "invio"), "dashboard"),
                (KeyCode::Char('s'), "s", tr!("stop", "ferma")),
                (KeyCode::Char('l'), "l", tr!("keep running on quit", "lascia attivo all'uscita")),
            ]);
        }
        if ctx.servers.iter().any(|s| !s.running()) {
            k.push((KeyCode::Char('x'), "x", tr!("clear the ended", "togli i terminati")));
        }
        k.push((KeyCode::Esc, "esc", tr!("back", "indietro")));
        k
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        if ctx.servers.is_empty() {
            let mut t = vec![
                Line::from(sp(tr!("no servers running", "nessun server in esecuzione"), st(WARN))),
                Line::from(sp(
                    tr!(
                        "start one from «start server»; in the dashboard esc leaves it in the background",
                        "avviane uno da «avvia server»; nella dashboard esc lo lascia in background"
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
            if ctx.adopting() {
                let msg = tr!("looking for the ones left running…", "cerco quelli rimasti attivi…");
                t.insert(1, Line::from(sp(format!("{} {msg}", super::widgets::spinner()), st(LOAD))));
            }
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
                let on_exit = match s.host() {
                    Some(_) => sp(tr!("stays (it's on the host)", "resta (è sull'host)"), st(DIM)),
                    None if !s.running() => sp("—", st(DIM)),
                    None if s.keep => sp(tr!("keeps running", "resta attivo"), bold(WARN)),
                    None if !s.stops_on_quit() => {
                        sp(tr!("stays (from another Corral)", "resta (di un altro Corral)"), st(CYAN))
                    }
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
                    cell(hms(d.uptime())),
                    cell(d.requests.to_string()),
                    cell(format!("{:.1}", gen_rate(s))),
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
        if let Ev::Answer("stop", Answer::Yes) = ev {
            if let Some(s) = ctx.servers.iter_mut().find(|s| s.id == self.target) {
                s.stop();
            }
            return Act::None;
        }
        if let Some(Hit::Open(i)) = self.list.on(ev)
            && let Some(s) = ctx.servers.get(i)
        {
            return Act::Push(screen_of(s));
        }
        let sel = self.list.sel;
        match key(ev) {
            Some(KeyCode::Char('s')) if ctx.servers.get(sel).is_some_and(|s| s.running()) => {
                let s = &ctx.servers[sel];
                self.target = s.id;
                let q = if s.stops == 0 {
                    trf!("stop {}? (its models unload)", "fermo {}? (i suoi modelli si scaricano)", s.dash.alias())
                } else {
                    trf!("kill {}? (it isn't stopping)", "uccido {}? (non si sta fermando)", s.dash.alias())
                };
                ctx.ask("stop", Modal::ask(&q, false));
            }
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
