//! The control room: everything running at a glance and at hand (audit §5.3). On top the totals and
//! a memory map (each GPU and the RAM, a segment per item that holds memory there); then one tree
//! of the single servers and the routers, each router's models under it; at the bottom the
//! selected item's details with its own log lines, or the history (h), or the alerts (!).
//!
//! What it shows is `fleet::snapshot` of `ctx.servers`, taken at every frame (no I/O). Actions:
//! enter its dashboard, l/u load/unload a router's model, r restart, s stop, S stop all, a start
//! another model through the planner (what fits now, what to unload first, a lighter preset), k
//! keep running on quit, c copy the URL, t try it, e edit its preset or profile; on a router's
//! model the rules: p pin, i idle minutes before a real unload, g its GPUs.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::dashboard::{Test, copy, log_line, quit_note, screen_of, spark, tone_color};
use super::widgets::*;
use super::{Act, Answer, Ctx, Ev, Key, Screen, Task, answer, config};
use crate::common::*;
use crate::dashboard::Tone;
use crate::fleet::history::{self, Span as HSpan, Summary};
use crate::fleet::planner::{self, Need, Verdict};
use crate::fleet::{self, Dev, Device, Fleet, Item, Kind, MemSource, State as IState, alerts};
use crate::server::Server;
use crate::{models, preset, router};

/// How many alerts the alerts pane keeps in view.
const ALERTS_SHOWN: usize = 50;
/// How often the history is read again while it's on screen.
const HISTORY_EVERY: Duration = Duration::from_secs(60);
/// Generation speed samples kept per item for its sparkline (one a second).
const SPARK: usize = 30;

/// What the bottom pane shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pane {
    Detail,
    History(HSpan),
    Alerts,
}

/// A model to start once the planner has spoken: its file and the preset chosen.
#[derive(Clone, Debug)]
pub(crate) struct Start {
    pub model: PathBuf,
    pub preset: String,
}

/// The lighter preset the planner offers, and what to unload for it.
type Lighter = Option<(String, Vec<String>)>;

/// What the memory estimate found: the model's need with its preset, and with the lighter ones.
pub(crate) struct Estimate {
    pub start: Start,
    pub need: Option<Need>,
    pub lighter: Vec<(String, Need)>,
}

pub struct ControlRoom {
    list: List,
    /// the item keys in the tree's order, as last drawn
    keys: Vec<String>,
    /// the selected item: the selection follows it while rows come and go
    sel_key: Option<String>,
    /// the item the open question is about
    target: String,
    /// a router model's load, unload or restart; the unloads before a start
    job: Option<Task<Result<String, String>>>,
    /// started when `job` is done (the planner's "after unloading")
    then_start: Option<Start>,
    /// the local models, for a (start another)
    scanning: Option<Task<Vec<models::Local>>>,
    picks: Vec<PathBuf>,
    /// the model picked, waiting for its preset
    picked: Option<PathBuf>,
    estimating: Option<Task<Estimate>>,
    /// the verdict's start (and the lighter preset), while its question is open
    offer: Option<(Start, Lighter)>,
    /// the model whose "it already runs" question is open
    already: Option<Start>,
    /// a verdict to act on at the next tick (the tests give one)
    decided: Option<(Start, Verdict)>,
    pane: Pane,
    history: Vec<Summary>,
    history_task: Option<Task<Vec<Summary>>>,
    history_at: Option<Instant>,
    /// generation speed per item key, one sample a second
    rates: BTreeMap<String, VecDeque<f64>>,
    sampled: Option<Instant>,
    /// (profile, model id) -> its GPUs, from its preset (read in the background: presets read
    /// the disk); None = to read again
    gpus: Option<BTreeMap<(String, String), String>>,
    gpus_task: Option<Task<BTreeMap<(String, String), String>>>,
    /// a test prompt and its server's id, shown in the bottom pane
    test: Option<(u64, Test)>,
}

impl Default for ControlRoom {
    fn default() -> Self {
        Self::new()
    }
}

impl ControlRoom {
    pub fn new() -> Self {
        Self {
            list: List::new(0),
            keys: vec![],
            sel_key: None,
            target: String::new(),
            job: None,
            then_start: None,
            scanning: None,
            picks: vec![],
            picked: None,
            estimating: None,
            offer: None,
            already: None,
            decided: None,
            pane: Pane::Detail,
            history: vec![],
            history_task: None,
            history_at: None,
            rates: BTreeMap::new(),
            sampled: None,
            gpus: None,
            gpus_task: None,
            test: None,
        }
    }

    /// One that acts on `verdict` for `start` at its first tick.
    #[cfg(test)]
    pub(crate) fn deciding(start: Start, verdict: Verdict) -> Self {
        Self { decided: Some((start, verdict)), ..Self::new() }
    }

    /// The fleet now, with this computer's GPUs and RAM as detected at start-up when no server
    /// running here has read them yet.
    pub(crate) fn fleet(ctx: &Ctx) -> Fleet {
        let mut f = fleet::snapshot(&ctx.servers, &ctx.state);
        let has_gpus = f.devices.iter().any(|d| matches!(d.dev, Some(Dev::Gpu(_))));
        if !has_gpus && !ctx.hw.devs.is_empty() {
            let gpus = ctx.hw.devs.iter().enumerate().map(|(i, d)| Device {
                dev: Some(Dev::Gpu(i)),
                name: if d.desc.is_empty() { d.name.clone() } else { d.desc.clone() },
                total_mib: Some(d.total),
                used_mib: Some(d.total.saturating_sub(d.free)),
                free_mib: Some(d.free),
                ..Device::default()
            });
            let ram = f.devices.pop();
            f.devices = gpus.chain(ram).collect();
        }
        if let Some(ram) = f.devices.iter_mut().find(|d| d.dev == Some(Dev::Ram))
            && ram.free_mib.is_none()
            && ctx.hw.ram > 0
        {
            ram.free_mib = Some(ctx.hw.ram >> 20);
        }
        f
    }

    /// The selected item (before the first frame: the first row).
    fn selected<'a>(&self, f: &'a Fleet) -> Option<&'a Item> {
        match self.sel_key.as_deref() {
            Some(k) => f.get(k),
            None => f.items.get(self.list.sel),
        }
    }

    /// The rows' keys; the selection back on the item it was on.
    fn follow(&mut self, f: &Fleet) {
        self.keys = f.items.iter().map(|i| i.key.clone()).collect();
        self.list.set_len(self.keys.len());
        match self.sel_key.as_ref().and_then(|k| self.keys.iter().position(|x| x == k)) {
            Some(i) => self.list.sel = i,
            None => self.sel_key = self.keys.get(self.list.sel).cloned(),
        }
    }

    fn server<'a>(ctx: &'a Ctx, i: &Item) -> Option<&'a Server> {
        ctx.servers.iter().find(|s| s.id == i.server_id)
    }

    /// The GPUs of every model of every profile, from their presets (they read the disk: in a task).
    fn read_gpus(state: &State) -> BTreeMap<(String, String), String> {
        let mut out = BTreeMap::new();
        for (name, prof) in &state.routers {
            for e in &prof.models {
                if let Some((dev, ts)) = router::model_gpu(state, prof, &e.id)
                    && !dev.is_empty()
                {
                    let ts = if ts.is_empty() { String::new() } else { format!(" {ts}") };
                    out.insert((name.clone(), e.id.clone()), format!("{dev}{ts}"));
                }
            }
        }
        out
    }

    /// Pin, idle minutes, GPUs of a router's model: "pin · 30m · CUDA1".
    fn rules(&self, f: &Fleet, i: &Item) -> String {
        if i.kind != Kind::Model {
            return String::new();
        }
        let mut out = vec![];
        if i.pinned {
            out.push("pin".to_string());
        }
        if let Some(t) = i.ttl_min {
            out.push(format!("{t}m"));
        }
        let profile = i.parent.as_deref().and_then(|p| f.get(p)).map(|r| r.name.clone()).unwrap_or_default();
        if let Some(g) = self.gpus.as_ref().and_then(|g| g.get(&(profile, i.model_id.clone()))) {
            out.push(g.clone());
        }
        out.join(" · ")
    }

    // -- drawing -------------------------------------------------------------------------------

    fn totals(&self, f: &Fleet, ctx: &Ctx, w: u16) -> Line<'static> {
        let build = ctx.hw.version.split(" ·").next().unwrap_or("").to_string();
        let mut left = vec![];
        if let Some(i) = &ctx.hw.inst {
            left.push(sp("build ", st(DIM)));
            left.push(sp(if build.is_empty() { i.name.clone() } else { build }, bold(FG)));
            left.push(sp(format!(" · {}", i.backend), st(DIM)));
            left.push(sp("   ", st(FG)));
        }
        let servers = match f.servers {
            1 => tr!("1 server", "1 server").to_string(),
            n => trf!("{n} servers", "{n} server"),
        };
        left.push(sp(servers, st(FG)));
        left.push(sp(" · ", st(FAINT)));
        let up = match f.models_up {
            1 => tr!("1 model up", "1 modello attivo").to_string(),
            n => trf!("{n} models up", "{n} modelli attivi"),
        };
        left.push(sp(up, st(FG)));
        left.push(sp(" · ", st(FAINT)));
        let q = f.queued;
        left.push(sp(trf!("{q} queued", "{q} in coda"), if q > 0 { bold(WARN) } else { st(FG) }));
        if let Some(n) = self.busy_note() {
            let used: usize = left.iter().map(|s| len(&s.content)).sum();
            let pad = (w as usize).saturating_sub(used + len(&n) + 1);
            left.push(sp(" ".repeat(pad.max(3)), st(FG)));
            left.push(sp(n, bold(WARN)));
        }
        Line::from(left)
    }

    /// What runs in the background, for the totals' line.
    fn busy_note(&self) -> Option<String> {
        if self.estimating.is_some() {
            Some(trf!("{} estimating the memory…", "{} stimo la memoria…", spinner()))
        } else if self.job.is_some() {
            Some(trf!("{} asking the router…", "{} richiesta al router…", spinner()))
        } else if self.scanning.is_some() {
            Some(trf!("{} looking for the models…", "{} cerco i modelli…", spinner()))
        } else {
            None
        }
    }

    fn memory(&self, frame: &mut Frame, area: Rect, f: &Fleet) {
        let blk = panel(tr!("memory", "memoria"), LOAD);
        let inner = blk.inner(area);
        frame.render_widget(blk, area);
        let lines: Vec<Line> = f.devices.iter().map(|d| device_line(d, f, inner.width)).collect();
        frame.render_widget(Paragraph::new(lines), inner);
    }

    fn tree(&mut self, frame: &mut Frame, area: Rect, f: &Fleet, ctx: &Ctx) {
        let wide = area.width >= 110;
        let gpu_column = area.width >= 140; // else the memory map and the details say which GPU
        let rows: Vec<Vec<Span<'static>>> = f
            .items
            .iter()
            .enumerate()
            .map(|(n, i)| {
                let last_child = i.kind == Kind::Model && f.items.get(n + 1).is_none_or(|x| x.kind != Kind::Model);
                let name = match i.kind {
                    Kind::Model => format!("{} {}", if last_child { "└" } else { "├" }, i.name),
                    Kind::Router => format!("{} (router)", i.name),
                    Kind::Server => i.name.clone(),
                };
                let name_style = if i.kind == Kind::Model { st(FG) } else { bold(FG) };
                let mut name = vec![sp(name, name_style)];
                if !wide && !i.host.is_empty() && i.kind != Kind::Model {
                    name[0].content = format!("{} @{}", name[0].content, i.host).into();
                }
                let state = state_span(i, ctx, true);
                let rate = self.rates.get(&i.key);
                let speed = match i.gen_tps.now {
                    Some(v) if wide => {
                        let s = rate.map(spark).unwrap_or_default();
                        let tail: String = s.chars().skip(s.chars().count().saturating_sub(6)).collect();
                        format!("{v:.1} {tail}")
                    }
                    Some(v) => format!("{v:.1}"),
                    None => "—".into(),
                };
                let mut row = name;
                if wide {
                    row.push(sp(place(i), st(if i.host.is_empty() { DIM } else { CYAN })));
                }
                row.push(state);
                if gpu_column {
                    row.push(cell(gpu_cell(i)));
                }
                row.extend([
                    sp(vram_cell(i), st(LOAD)),
                    cell(ctx_cell(i)),
                    cell(i.slots.map_or("—".into(), |(b, t)| format!("{b}/{t}"))),
                    sp(
                        i.queue.map_or("—".into(), |q| q.to_string()),
                        if i.queue.unwrap_or(0) > 0 { bold(WARN) } else { st(FG) },
                    ),
                    sp(speed, st(SLOT)),
                ]);
                if wide {
                    row.push(sp(idle_cell(i), st(DIM)));
                }
                row.push(sp(self.rules(f, i), st(CYAN)));
                row
            })
            .collect();
        let mut head = vec![tr!("model", "modello")];
        if wide {
            head.push(tr!("where", "dove"));
        }
        head.push(tr!("state", "stato"));
        if gpu_column {
            head.push("GPU");
        }
        head.extend(["VRAM", "ctx", "slot", tr!("queue", "coda"), "gen t/s"]);
        if wide {
            head.push(tr!("last", "ultimo"));
        }
        head.push(tr!("rules", "regole"));
        let blk = panel(tr!("servers and models", "server e modelli"), SLOT);
        let inner = blk.inner(area);
        frame.render_widget(blk, area);
        self.list.draw(frame, inner, &head, rows, ctx);
    }

    fn bottom(&mut self, frame: &mut Frame, area: Rect, f: &Fleet, ctx: &Ctx) {
        if let Some((_, t)) = &self.test {
            t.draw(frame, area);
            return;
        }
        match self.pane {
            Pane::Alerts => alerts_pane(frame, area),
            Pane::History(span) => self.history_pane(frame, area, f, span),
            Pane::Detail => {
                let Some(i) = self.selected(f) else { return };
                let wide = area.width >= 100;
                let [left, right] = if wide {
                    Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(area)
                } else {
                    [area, Rect::default()]
                };
                let detail = self.detail(f, i, ctx);
                let title = trf!("{} · details", "{} · dettagli", i.name);
                frame.render_widget(Paragraph::new(detail).block(panel(&title, SIDE)), left);
                if wide && let Some(s) = Self::server(ctx, i) {
                    own_log(frame, right, s, i);
                }
            }
        }
    }

    fn detail(&self, f: &Fleet, i: &Item, ctx: &Ctx) -> Vec<Line<'static>> {
        let k = |s: &str| sp(format!("{s:<10}"), st(DIM));
        let na = || tr!("n/a", "n/d").to_string();
        let mut t = vec![Line::from(vec![
            k(tr!("state", "stato")),
            state_span(i, ctx, false),
            sp(if i.host.is_empty() { String::new() } else { trf!(" · on {}", " · su {}", i.host) }, st(CYAN)),
        ])];
        let file = if i.file.is_empty() { na() } else { fname(&i.file).to_string() };
        t.push(Line::from(vec![k(tr!("file", "file")), sp(file, bold(FG))]));
        let mut q = vec![k("quant"), cell(if i.quant.is_empty() { na() } else { i.quant.clone() })];
        if !i.preset.is_empty() {
            q.push(sp(" · preset ", st(DIM)));
            q.push(cell(i.preset.clone()));
        }
        t.push(Line::from(q));
        let rate = |r: Option<f64>| r.map_or(na(), |v| format!("{v:.1}"));
        let mut speed = vec![
            k(tr!("speed", "velocità")),
            sp(format!("pp {} · tg {} tok/s", rate(i.prompt_tps.avg), rate(i.gen_tps.avg)), st(FG)),
            sp(tr!(" (5 min)", " (5 min)"), st(DIM)),
        ];
        if let (Some(out), Some(secs)) = (i.tokens_out, i.gen_secs.filter(|s| *s > 0.0)) {
            speed.push(sp(trf!(" · overall tg {:.1}", " · tg complessivo {:.1}", out as f64 / secs), st(DIM)));
        }
        t.push(Line::from(speed));
        let n = |v: Option<u64>| v.map_or(na(), |v| v.to_string());
        t.push(Line::from(vec![
            k(tr!("requests", "richieste")),
            sp(n(i.requests), bold(FG)),
            sp(format!(" · token {}+{}", n(i.tokens_in), n(i.tokens_out)), st(FG)),
            sp(tr!(" · errors ", " · errori "), st(DIM)),
            sp(i.errors.to_string(), if i.errors > 0 { bold(ERR) } else { st(FG) }),
            sp(" · warning ", st(DIM)),
            sp(i.warnings.to_string(), st(if i.warnings > 0 { WARN } else { FG })),
        ]));
        let mem: Vec<String> = i
            .memory
            .iter()
            .map(|m| {
                let b = m.bytes.map_or(na(), size);
                format!("{} {b} ({})", dev_name(m.dev), m.source.label())
            })
            .collect();
        t.push(Line::from(vec![
            k(tr!("memory", "memoria")),
            sp(if mem.is_empty() { "—".into() } else { mem.join(" · ") }, st(LOAD)),
        ]));
        let mut up = vec![k("uptime"), cell(i.uptime_s.map_or(na(), hms))];
        up.push(sp(tr!(" · idle ", " · inattivo "), st(DIM)));
        up.push(cell(i.idle_s.map_or(na(), hms)));
        if !i.pids.is_empty() {
            let pids: Vec<String> = i.pids.iter().map(u32::to_string).collect();
            up.push(sp(format!(" · pid {}", pids.join(",")), st(DIM)));
        }
        t.push(Line::from(up));
        if i.kind == Kind::Model {
            let r = self.rules(f, i);
            let r = if r.is_empty() {
                tr!("none (p pin · i idle · g GPU)", "nessuna (p fissa · i inattività · g GPU)").into()
            } else {
                r
            };
            t.push(Line::from(vec![k(tr!("rules", "regole")), sp(r, st(CYAN))]));
        }
        if !i.endpoint.is_empty() {
            let mut at = vec![k("endpoint"), sp(format!("http://{}/v1", i.endpoint), st(DIM))];
            if !i.model_id.is_empty() && i.kind == Kind::Model {
                at.push(sp(format!(" · model \"{}\"", i.model_id), st(DIM)));
            }
            t.push(Line::from(at));
        }
        t
    }

    fn history_pane(&self, frame: &mut Frame, area: Rect, f: &Fleet, span: HSpan) {
        let title = trf!("history · {} (h: next)", "storico · {} (h: avanti)", span.label());
        let blk = panel(&title, CYAN);
        let inner = blk.inner(area);
        frame.render_widget(blk, area);
        let mine = self.selected(f).map(|i| match i.kind {
            Kind::Model => (
                f.get(i.parent.as_deref().unwrap_or("")).map(|r| r.name.clone()).unwrap_or_default(),
                i.model_id.clone(),
            ),
            _ => (i.name.clone(), String::new()),
        });
        let mut lines = vec![];
        if self.history_task.is_some() && self.history.is_empty() {
            lines.push(Line::from(sp(format!("{} {}", spinner(), tr!("reading…", "lettura…")), st(DIM))));
        } else if self.history.is_empty() {
            lines.push(Line::from(sp(
                tr!("nothing recorded in this span", "niente registrato in questo periodo"),
                st(DIM),
            )));
        }
        let now = unix_now();
        for s in &self.history {
            let who = if s.model.is_empty() { s.server.clone() } else { format!("{} · {}", s.server, s.model) };
            let hit = mine.as_ref().is_some_and(|(srv, m)| *srv == s.server && *m == s.model);
            let rate = |r: Option<f64>| r.map_or("—".into(), |v| format!("{v:.0}"));
            let peak = s.peak_mib.map_or("—".into(), |m| size(m << 20));
            lines.push(Line::from(vec![
                sp(if hit { "▸ " } else { "  " }, st(SIDE)),
                sp(format!("{:<22}", clip(&who, 22)), if hit { bold(FG) } else { st(FG) }),
                sp(trf!("{:>6} req", "{:>6} rich", s.requests), st(FG)),
                sp(format!("  tok {}+{}", s.tokens_in, s.tokens_out), st(DIM)),
                sp(format!("  pp {} tg {}", rate(s.prompt_tps), rate(s.gen_tps)), st(SLOT)),
                sp(trf!("  err {}", "  err {}", s.errors), st(if s.errors > 0 { ERR } else { DIM })),
                sp(format!("  max {peak}"), st(LOAD)),
                sp(format!("  {}", ago(now, s.last)), st(DIM)),
            ]));
        }
        frame.render_widget(Paragraph::new(lines), inner);
    }

    // -- the actions ---------------------------------------------------------------------------

    /// A request to a router is under way (says so): one at a time, so that its answer, and the
    /// start that may follow it (the planner's), aren't lost.
    fn busy(&self, ctx: &mut Ctx) -> bool {
        if self.job.is_some() {
            ctx.toast(
                tr!("wait: a request to the router is under way", "attendi: è in corso una richiesta al router"),
                WARN,
            );
        }
        self.job.is_some()
    }

    /// Load or unload router model `i` (`load`), or restart it (`None`: unload, then load).
    fn model_job(&mut self, ctx: &mut Ctx, i: &Item, load: Option<bool>) {
        if self.busy(ctx) {
            return;
        }
        let Some(s) = Self::server(ctx, i) else { return };
        let (c, id) = (s.control(), i.model_id.clone());
        self.job = Some(Task::once(move || match load {
            Some(true) => c.load(&id).map(|()| trf!("{id}: loading", "{id}: caricamento avviato")),
            Some(false) => c.unload(&id).map(|()| trf!("{id}: unloaded", "{id}: scaricato")),
            None => {
                c.unload(&id)?;
                // the router may still be letting it go: a few tries
                let mut last = String::new();
                for _ in 0..5 {
                    std::thread::sleep(Duration::from_millis(500));
                    match c.load(&id) {
                        Ok(()) => return Ok(trf!("{id}: restarting", "{id}: lo riavvio")),
                        Err(e) => last = e,
                    }
                }
                Err(last)
            }
        }));
    }

    /// The question before stopping server `s` (a second stop kills).
    fn ask_stop(&mut self, ctx: &mut Ctx, id: u64) {
        let Some(s) = ctx.servers.iter().find(|s| s.id == id) else { return };
        self.target = id.to_string();
        let q = if s.stops == 0 && s.dash.is_router() {
            trf!("stop {}? (its models unload)", "fermo {}? (i suoi modelli si scaricano)", s.dash.alias())
        } else if s.stops == 0 {
            trf!("stop {}?", "fermo {}?", s.dash.alias())
        } else {
            trf!("kill {}? (it isn't stopping)", "uccido {}? (non si sta fermando)", s.dash.alias())
        };
        ctx.ask("stop", Modal::ask(&q, false));
    }

    fn ask_stop_all(&mut self, ctx: &mut Ctx) {
        let up: Vec<&Server> = ctx.servers.iter().filter(|s| s.running()).collect();
        if up.is_empty() {
            return ctx.toast(tr!("nothing is running", "non c'è niente in esecuzione"), WARN);
        }
        let mut body: Vec<Line<'static>> = up
            .iter()
            .map(|s| {
                let host = s.host().map_or(String::new(), |h| format!(" @{h}"));
                Line::from(vec![
                    sp("● ", st(OK)),
                    sp(s.dash.alias().to_string(), bold(FG)),
                    sp(format!("{host}  {}", s.dash.endpoint()), st(DIM)),
                ])
            })
            .collect();
        if up.iter().any(|s| s.dash.is_router()) {
            body.push(Line::default());
            body.push(Line::from(sp(tr!("their models unload", "i loro modelli si scaricano"), st(DIM))));
        }
        let title = match up.len() {
            1 => trf!("stop {}?", "fermo {}?", up[0].dash.alias()),
            n => trf!("stop all {n} servers?", "fermo tutti i {n} server?"),
        };
        ctx.ask("stop-all", Modal::confirm(&title, body, false));
    }

    /// A rule of router model `i` changed: saved, and handed to the running routers.
    fn set_rule(&mut self, ctx: &mut Ctx, i: &Item, change: impl FnOnce(&mut router::Rule) -> String) {
        let Some(profile) = self.profile_of(ctx, i) else { return };
        let Some(prof) = ctx.state.routers.get_mut(&profile) else { return };
        let mut rule = prof.rules.get(&i.model_id).cloned().unwrap_or_default();
        let msg = change(&mut rule);
        router::set_rule(prof, &i.model_id, rule);
        ctx.save();
        fleet::apply_rules(&mut ctx.servers, &ctx.state);
        ctx.toast(format!("✓ {}: {msg}", i.model_id), OK);
    }

    /// The profile of router model `i` when its rules can be set here: a router of this computer
    /// with its profile saved here. Else says why.
    fn profile_of(&self, ctx: &mut Ctx, i: &Item) -> Option<String> {
        if i.kind != Kind::Model {
            ctx.toast(
                tr!(
                    "rules are for a router's models: pick one",
                    "le regole sono per i modelli di un router: scegline uno"
                ),
                WARN,
            );
            return None;
        }
        if !i.host.is_empty() {
            ctx.toast(trf!("its rules are set on {}", "le sue regole si impostano su {}", i.host), WARN);
            return None;
        }
        let name = Self::server(ctx, i).map(|s| s.dash.alias().to_string())?;
        if !ctx.state.routers.get(&name).is_some_and(|p| p.models.iter().any(|e| e.id == i.model_id)) {
            ctx.error(trf!(
                "«{}» isn't a model of the profile {name} saved here",
                "«{}» non è un modello del profilo {name} salvato qui",
                i.model_id
            ));
            return None;
        }
        Some(name)
    }

    fn ask_gpu(&mut self, ctx: &mut Ctx, i: &Item) {
        let Some(profile) = self.profile_of(ctx, i) else { return };
        self.target = i.key.clone();
        let cur = ctx.state.routers.get(&profile).and_then(|p| router::model_gpu(&ctx.state, p, &i.model_id));
        let cur = cur.map(|(d, _)| d).unwrap_or_default();
        let mut values: Vec<String> = vec![String::new()];
        values.extend(ctx.hw.devs.iter().map(|d| d.name.clone()));
        if ctx.hw.devs.len() > 1 {
            values.push(ctx.hw.devs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(","));
        }
        if !values.contains(&cur) {
            values.push(cur.clone());
        }
        let refs: Vec<&str> = values.iter().map(String::as_str).collect();
        let title =
            trf!("GPUs of {} (at the router's next start)", "GPU di {} (al prossimo avvio del router)", i.model_id);
        ctx.ask(
            "gpu",
            choices_modal(&title, &refs, &cur, tr!("any (llama.cpp decides)", "qualsiasi (decide llama.cpp)")),
        );
        self.picks = values.into_iter().map(PathBuf::from).collect();
    }

    fn set_gpu(&mut self, ctx: &mut Ctx, device: &str) {
        let f = Self::fleet(ctx);
        let Some(i) = f.get(&self.target).cloned() else { return };
        let Some(profile) = self.profile_of(ctx, &i) else { return };
        let Some(prof) = ctx.state.routers.get(&profile).cloned() else { return };
        let ts = router::model_gpu(&ctx.state, &prof, &i.model_id).map(|(_, ts)| ts).unwrap_or_default();
        match router::set_model_gpu(&mut ctx.state, &prof, &i.model_id, device, &ts) {
            Ok(name) => {
                ctx.save();
                (self.gpus, self.gpus_task) = (None, None); // read again
                let on =
                    if device.is_empty() { tr!("any GPU", "qualsiasi GPU").to_string() } else { device.to_string() };
                ctx.toast(
                    trf!(
                        "✓ {}: {on} (preset «{name}»), at the router's next start: r restarts it",
                        "✓ {}: {on} (preset «{name}»), dal prossimo avvio del router: r lo riavvia",
                        i.model_id
                    ),
                    OK,
                );
            }
            Err(e) => ctx.error(e),
        }
    }

    // -- starting another model ----------------------------------------------------------------

    fn scan(&mut self, ctx: &mut Ctx) {
        if ctx.hw.inst.is_none() {
            return ctx.error(tr!("no active llama.cpp install", "nessuna installazione di llama.cpp attiva"));
        }
        if self.scanning.is_none() {
            let state = ctx.state.clone();
            self.scanning = Some(Task::once(move || models::scan(&state)));
        }
        ctx.refresh_devices(); // the free memory as it is now, for the planner
    }

    fn offer_models(&mut self, found: Vec<models::Local>, ctx: &mut Ctx) {
        if found.is_empty() {
            return ctx
                .toast(tr!("no local models: download one first", "nessun modello locale: prima scaricane uno"), WARN);
        }
        let items: Vec<Choice> = found.iter().map(|m| (m.path.clone(), m.size, sp(m.source, st(DIM)))).collect();
        let last = ctx.state.last_model.clone();
        let sel = found.iter().position(|m| Some(ps(&m.path)) == last).unwrap_or(0);
        self.picks = found.into_iter().map(|m| m.path).collect();
        let title = tr!("start · which model?", "avvia · quale modello?");
        ctx.ask("model", model_picker(title, tr!("source", "fonte"), &items, sel));
    }

    fn pick_preset(&mut self, model: PathBuf, ctx: &mut Ctx) {
        let names = preset::preset_names(&ctx.state, &model);
        if names.len() <= 1 {
            let name = names.into_iter().next().unwrap_or_else(|| preset::preset_name(&ctx.state, &model));
            return self.estimate(ctx, Start { model, preset: name });
        }
        let cur = preset::preset_name(&ctx.state, &model);
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let title = trf!("{} · which preset?", "{} · quale preset?", fname(&ps(&model)));
        ctx.ask("preset", choices_modal(&title, &refs, &cur, ""));
        self.picks = names.into_iter().map(PathBuf::from).collect();
        self.picked = Some(model);
    }

    /// The model's memory with its preset and the lighter ones: measured by a router that ran
    /// it, else llama-fit-params, else the file's size. In the background (fit takes seconds).
    fn estimate(&mut self, ctx: &mut Ctx, start: Start) {
        let Some(inst) = ctx.hw.inst.clone() else { return };
        let file = ps(&start.model);
        let measured = ctx
            .servers
            .iter()
            .filter(|s| s.host().is_none())
            .flat_map(|s| s.dash.m.models.iter())
            .filter(|m| m.file == file)
            .find_map(planner::need_measured);
        let split = ctx.hw.devs.len() > 1;
        let state = ctx.state.clone();
        self.estimating = Some(Task::once(move || {
            let need_of = |name: &str| {
                let p = preset::get_named(&state, &start.model, name);
                preset::fit_params(&inst, &start.model, &p).ok().and_then(|fit| planner::need_from_fit(&fit, split))
            };
            let need =
                measured.or_else(|| need_of(&start.preset)).or_else(|| planner::need_from_size(&start.model, split));
            let lighter = planner::lighter_presets(&state, &start.model, &start.preset)
                .into_iter()
                .filter_map(|name| Some((name.clone(), need_of(&name)?)))
                .collect();
            Estimate { start, need, lighter }
        }));
    }

    /// The planner's verdict on an estimate, against the memory free now.
    pub(crate) fn planned(&mut self, ctx: &mut Ctx, e: Estimate) -> Act {
        let f = Self::fleet(ctx);
        let Some(need) = e.need else {
            // nothing to go by: llama.cpp's own --fit decides
            return self.launch(ctx, e.start);
        };
        let no_gpus = !f.devices.iter().any(|d| matches!(d.dev, Some(Dev::Gpu(_))));
        let cpu = ctx.hw.inst.as_ref().is_some_and(|i| i.backend.eq_ignore_ascii_case("cpu"));
        if no_gpus && !cpu && need.per_dev.keys().any(|d| *d != Dev::Ram) {
            // a GPU whose free memory nothing reads (AMD or Intel through Vulkan, say): comparing
            // its need with the free RAM would say nonsense
            ctx.toast(
                tr!(
                    "the GPU's free memory can't be read here: llama.cpp's --fit decides what fits",
                    "la memoria libera della GPU qui non si legge: decide --fit di llama.cpp cosa ci sta"
                ),
                WARN,
            );
            return self.launch(ctx, e.start);
        }
        let on_ram = |mut n: Need| {
            if no_gpus && let Some(b) = n.per_dev.remove(&Dev::Gpus) {
                *n.per_dev.entry(Dev::Ram).or_default() += b; // a computer without GPUs: all in RAM
            }
            n
        };
        let lighter: Vec<(String, Need)> = e.lighter.into_iter().map(|(n, need)| (n, on_ram(need))).collect();
        let verdict = planner::plan(&on_ram(need), &f, &lighter, planner::Margins::default());
        self.verdict(ctx, &f, e.start, verdict)
    }

    /// Act on a verdict: start now, or ask what to unload first, or offer the lighter preset.
    pub(crate) fn verdict(&mut self, ctx: &mut Ctx, f: &Fleet, start: Start, v: Verdict) -> Act {
        let what = fname(&ps(&start.model)).to_string();
        let names = |keys: &[String]| -> Vec<Line<'static>> {
            keys.iter()
                .filter_map(|k| f.get(k))
                .map(|i| {
                    let router =
                        i.parent.as_deref().and_then(|p| f.get(p)).map_or(String::new(), |r| format!(" ({})", r.name));
                    let idle = i.idle_s.map_or(String::new(), |s| trf!(" · idle {}", " · inattivo da {}", hms(s)));
                    Line::from(vec![
                        sp("○ ", st(WARN)),
                        sp(i.name.clone(), bold(FG)),
                        sp(format!("{router}  {}{idle}", vram_cell(i)), st(DIM)),
                    ])
                })
                .collect()
        };
        match v {
            Verdict::Fits => self.launch(ctx, start),
            Verdict::AfterUnloading { unload } => {
                let mut body = vec![Line::from(sp(
                    trf!(
                        "{what} with «{}» fits after unloading, least recently used first:",
                        "{what} con «{}» entra dopo aver scaricato, i meno usati per primi:",
                        start.preset
                    ),
                    st(FG),
                ))];
                body.extend(names(&unload));
                self.offer = Some((start, Some((String::new(), unload))));
                ctx.ask("room", Modal::confirm(tr!("make room?", "faccio spazio?"), body, true));
                Act::None
            }
            Verdict::NoRoom { short, lighter } => {
                let missing: Vec<String> =
                    short.iter().map(|(d, b)| format!("{} {}", dev_name(*d), size(*b))).collect();
                let mut body = vec![Line::from(sp(
                    trf!(
                        "{what} with «{}» doesn't fit even unloading the idle models: {} missing",
                        "{what} con «{}» non entra nemmeno scaricando i modelli inattivi: mancano {}",
                        start.preset,
                        missing.join(", ")
                    ),
                    st(WARN),
                ))];
                let mut rows = vec![];
                if let Some((name, unload)) = &lighter {
                    let after = if unload.is_empty() {
                        String::new()
                    } else {
                        trf!(" after unloading {}", " dopo aver scaricato {}", unload.len())
                    };
                    rows.push(vec![
                        cell(trf!("start it with «{name}»", "avvialo con «{name}»")),
                        sp(trf!("lighter: fits{after}", "più leggero: entra{after}"), st(DIM)),
                    ]);
                    body.extend(names(unload));
                }
                rows.push(vec![
                    cell(tr!("start it anyway", "avvialo lo stesso")),
                    sp(tr!("llama.cpp fits what it can (--fit)", "llama.cpp adatta quel che può (--fit)"), st(DIM)),
                ]);
                rows.push(vec![cell(tr!("cancel", "annulla")), sp("", st(DIM))]);
                self.offer = Some((start, lighter));
                let title = tr!("not enough memory", "memoria insufficiente");
                ctx.ask("no-room", Modal::choose(title, &["", ""], rows, 0).with_body(body).with_color(WARN));
                Act::None
            }
        }
    }

    /// Unload `keys` (router models), then start.
    fn make_room(&mut self, ctx: &mut Ctx, keys: &[String], start: Start) -> Act {
        if keys.is_empty() {
            return self.launch(ctx, start);
        }
        if self.busy(ctx) {
            return Act::None;
        }
        let f = Self::fleet(ctx);
        let jobs: Vec<(crate::server::ModelControl, String)> = keys
            .iter()
            .filter_map(|k| f.get(k))
            .filter_map(|i| Some((Self::server(ctx, i)?.control(), i.model_id.clone())))
            .collect();
        self.then_start = Some(start);
        self.job = Some(Task::once(move || {
            let mut done = vec![];
            for (c, id) in jobs {
                c.unload(&id).map_err(|e| format!("{id}: {e}"))?;
                done.push(id);
            }
            Ok(trf!("unloaded {}", "scaricati {}", done.join(", ")))
        }));
        Act::None
    }

    /// Start the model with its preset (selected for it, as the models screen does): the same
    /// path as there, with its "it already runs" question.
    fn launch(&mut self, ctx: &mut Ctx, start: Start) -> Act {
        preset::select_preset(&mut ctx.state, &start.model, &start.preset);
        let p = preset::get_preset(&ctx.state, &start.model);
        if config::running_copy(ctx, &start.model).is_some() {
            self.already = Some(start.clone());
        }
        let before = ctx.servers.len();
        let a = config::start(ctx, &start.model, &p);
        if ctx.servers.len() > before {
            fleet::apply_rules(&mut ctx.servers, &ctx.state);
        }
        a
    }

    // -- keys ----------------------------------------------------------------------------------

    fn answer(&mut self, tag: &str, a: &Answer, ctx: &mut Ctx) -> Act {
        let f = Self::fleet(ctx);
        let target = f.get(&self.target).cloned();
        match (tag, a) {
            ("stop", Answer::Yes) => {
                if let Some(s) = ctx.servers.iter_mut().find(|s| s.id.to_string() == self.target) {
                    s.stop();
                }
            }
            ("stop-all", Answer::Yes) => {
                for s in ctx.servers.iter_mut().filter(|s| s.running()) {
                    s.stop();
                }
            }
            ("unload", Answer::Yes) => {
                if let Some(i) = target {
                    self.model_job(ctx, &i, Some(false));
                }
            }
            ("restart-model", Answer::Yes) => {
                if let Some(i) = target {
                    self.model_job(ctx, &i, None);
                }
            }
            ("restart", Answer::Yes) => {
                if let Ok(id) = self.target.parse()
                    && let Err(e) = ctx.restart(id)
                {
                    ctx.error(e);
                }
            }
            ("prompt", Answer::Text(t)) if !t.is_empty() => {
                if let Some(i) = target
                    && let Some(s) = Self::server(ctx, &i)
                {
                    let model = if i.kind == Kind::Model { i.model_id.as_str() } else { "" };
                    self.test = Some((s.id, Test::start(s, model, t.clone())));
                }
            }
            ("ttl", Answer::Text(t)) => {
                if let Some(i) = target {
                    let t = t.trim();
                    let mins = if t.is_empty() || t == "0" { Ok(None) } else { t.parse::<u32>().map(Some) };
                    match mins {
                        Ok(m) => self.set_rule(ctx, &i, |r| {
                            r.ttl_min = m;
                            m.map_or(tr!("no idle unload", "nessuno scaricamento per inattività").into(), |m| {
                                trf!("it unloads after {m} idle minutes", "si scarica dopo {m} minuti di inattività")
                            })
                        }),
                        Err(_) => ctx.error(trf!("«{t}»: minutes, a whole number", "«{t}»: minuti, un numero intero")),
                    }
                }
            }
            ("gpu", Answer::Pick(n)) => {
                let device = self.picks.get(*n).map(|p| ps(p)).unwrap_or_default();
                self.set_gpu(ctx, &device);
            }
            ("model", Answer::Pick(n)) => {
                if let Some(m) = self.picks.get(*n).cloned() {
                    self.pick_preset(m, ctx);
                }
            }
            ("preset", Answer::Pick(n)) => {
                if let (Some(model), Some(name)) = (self.picked.take(), self.picks.get(*n)) {
                    let preset = ps(name);
                    self.estimate(ctx, Start { model, preset });
                }
            }
            ("room", Answer::Yes) => {
                if let Some((start, Some((_, unload)))) = self.offer.take() {
                    return self.make_room(ctx, &unload, start);
                }
            }
            ("no-room", Answer::Pick(n)) => {
                let Some((start, lighter)) = self.offer.take() else { return Act::None };
                let pick = if lighter.is_some() { *n } else { *n + 1 };
                match (pick, lighter) {
                    (0, Some((name, unload))) => {
                        return self.make_room(ctx, &unload, Start { preset: name, ..start });
                    }
                    (1, _) => return self.launch(ctx, start),
                    _ => {}
                }
            }
            (config::ALREADY, Answer::Pick(n)) => {
                if let Some(start) = self.already.take() {
                    let p = preset::get_preset(&ctx.state, &start.model);
                    return config::on_already(ctx, *n, &start.model, &p);
                }
            }
            _ => {}
        }
        if matches!(tag, "room" | "no-room") {
            self.offer = None;
        }
        Act::None
    }

    fn key(&mut self, code: KeyCode, ctx: &mut Ctx) -> Act {
        let f = Self::fleet(ctx);
        let sel = self.selected(&f).cloned();
        let server = sel.as_ref().and_then(|i| Self::server(ctx, i));
        let running = server.is_some_and(Server::running);
        let is_model = sel.as_ref().is_some_and(|i| i.kind == Kind::Model);
        match code {
            KeyCode::Char('a') => self.scan(ctx),
            KeyCode::Char('S') => self.ask_stop_all(ctx),
            KeyCode::Char('h') => {
                self.pane = match self.pane {
                    Pane::History(HSpan::Day) => Pane::History(HSpan::Week),
                    Pane::History(HSpan::Week) => Pane::History(HSpan::Month),
                    Pane::History(HSpan::Month) => Pane::Detail,
                    _ => Pane::History(HSpan::Day),
                };
                self.history_at = None; // read again for the new span
            }
            KeyCode::Char('x') if ctx.servers.iter().any(|s| !s.running()) => ctx.servers.retain(|s| s.running()),
            KeyCode::Char('!') => self.pane = if self.pane == Pane::Alerts { Pane::Detail } else { Pane::Alerts },
            KeyCode::Char('[' | ']') => {
                // to the previous or next server (a router's models are skipped)
                let tops: Vec<usize> = (0..f.items.len()).filter(|&n| f.items[n].kind != Kind::Model).collect();
                let cur = tops.iter().rposition(|&n| n <= self.list.sel).unwrap_or(0);
                let next = if code == KeyCode::Char(']') { cur + 1 } else { cur + tops.len().saturating_sub(1) };
                if let Some(&n) = tops.get(next % tops.len().max(1)) {
                    self.list.sel = n;
                    self.sel_key = f.items.get(n).map(|i| i.key.clone());
                }
            }
            _ => {
                let Some(i) = sel else { return Act::Pass };
                return self.item_key(code, &i, running, is_model, ctx);
            }
        }
        Act::None
    }

    /// The keys about the selected item `i`.
    fn item_key(&mut self, code: KeyCode, i: &Item, running: bool, is_model: bool, ctx: &mut Ctx) -> Act {
        let serving = i.processing.unwrap_or(0) + i.queue.unwrap_or(0);
        let loaded = i.state.holds_memory();
        let local = i.host.is_empty();
        let Some(s) = Self::server(ctx, i) else { return Act::Pass };
        let (sid, alias, base) = (s.id, s.dash.alias().to_string(), s.base.clone());
        let (uses_rpc, is_router, model) = (s.uses_rpc(), s.dash.is_router(), PathBuf::from(&s.dash.info.model));
        self.target = i.key.clone();
        let pick_model = || tr!("pick one of a router's models", "scegli uno dei modelli di un router");
        match code {
            KeyCode::Char('l') if is_model && running && loaded => {
                ctx.toast(trf!("{} is loaded already", "{} è già caricato", i.name), OK);
            }
            KeyCode::Char('l') if is_model && running => self.model_job(ctx, i, Some(true)),
            KeyCode::Char('u') if is_model && running && !loaded => {
                ctx.toast(trf!("{} isn't loaded", "{} non è caricato", i.name), OK);
            }
            KeyCode::Char('u') if is_model && running && serving > 0 => {
                let q = trf!(
                    "{} is serving {serving} requests: unload it anyway?",
                    "{} sta servendo {serving} richieste: lo scarico lo stesso?",
                    i.name
                );
                ctx.ask("unload", Modal::ask(&q, false));
            }
            KeyCode::Char('u') if is_model && running => self.model_job(ctx, i, Some(false)),
            KeyCode::Char('l' | 'u') => ctx.toast(pick_model(), WARN),
            KeyCode::Char('r') if is_model && running => {
                let busy = if serving > 0 {
                    trf!(" ({serving} requests in progress are cut)", " ({serving} richieste in corso si interrompono)")
                } else {
                    String::new()
                };
                let q = trf!("restart {} (unload, load)?{busy}", "riavvio {} (scarica, carica)?{busy}", i.name);
                ctx.ask("restart-model", Modal::ask(&q, serving == 0));
            }
            KeyCode::Char('r') if !local => ctx
                .error(tr!("it runs on another computer: restart it there", "gira su un altro computer: riavvialo lì")),
            KeyCode::Char('r') => {
                self.target = sid.to_string();
                let q = trf!(
                    "restart {alias} with the preset it ran, as saved now? (requests in progress are cut)",
                    "riavvio {alias} col preset con cui girava, com'è salvato ora? (le richieste in corso si interrompono)"
                );
                ctx.ask("restart", Modal::ask(&q, false));
            }
            KeyCode::Char('s') if running => self.ask_stop(ctx, sid),
            KeyCode::Char('k') if !local => ctx.toast(
                tr!(
                    "it's on another computer: quitting Corral only closes the tunnel",
                    "è su un altro computer: uscire da Corral chiude solo il tunnel"
                ),
                OK,
            ),
            KeyCode::Char('k') if uses_rpc => ctx.toast(
                tr!(
                    "it uses other hosts' GPUs: the links end with Corral, and the server with them",
                    "usa GPU di altri host: i collegamenti finiscono con Corral, e il server con loro"
                ),
                WARN,
            ),
            KeyCode::Char('k') if running => {
                if let Some(s) = ctx.servers.iter_mut().find(|s| s.id == sid) {
                    s.set_keep(!s.keep);
                    let msg = if s.keep {
                        trf!("{alias} stays running when Corral quits", "{alias} resta attivo all'uscita di Corral")
                    } else if s.stops_on_quit() {
                        trf!("{alias} stops when Corral quits", "{alias} si ferma all'uscita di Corral")
                    } else {
                        // another Corral, still running, started it: it stops with that one
                        trf!(
                            "{alias} stops when the Corral that started it quits",
                            "{alias} si ferma all'uscita del Corral che l'ha avviato"
                        )
                    };
                    ctx.toast(msg, OK);
                }
            }
            KeyCode::Char('c') if running => copy(ctx, &format!("{base}/v1")),
            KeyCode::Char('t') if running && i.kind == Kind::Router => ctx.toast(pick_model(), WARN),
            KeyCode::Char('t') if running => {
                let title = trf!("test prompt · {}", "prompt di prova · {}", i.name);
                let hint = tr!("streamed answer in the bottom pane", "risposta in streaming nel riquadro in basso");
                ctx.ask("prompt", Modal::prompt(&title, hint, ""));
            }
            KeyCode::Char('e') if !local => {
                ctx.toast(trf!("its presets are on {}", "i suoi preset sono su {}", i.host), WARN)
            }
            KeyCode::Char('e') if is_router => {
                if ctx.state.routers.contains_key(&alias) {
                    return Act::Push(Box::new(super::router::Editor::new(&alias)));
                }
                ctx.error(trf!("no profile «{alias}» here", "nessun profilo «{alias}» qui"));
            }
            KeyCode::Char('e') => return Act::Push(Box::new(config::Config::new(ctx, &model, None))),
            KeyCode::Char('p') => self.set_rule(ctx, i, |r| {
                r.pin = !r.pin;
                if r.pin {
                    tr!("pinned: loaded again if unloaded", "fissato: ricaricato se scaricato").into()
                } else {
                    tr!("not pinned", "non fissato").into()
                }
            }),
            KeyCode::Char('i') => {
                if let Some(profile) = self.profile_of(ctx, i) {
                    let cur = ctx.state.routers[&profile].rules.get(&i.model_id).and_then(|r| r.ttl_min);
                    let title = trf!(
                        "{}: unload after how many idle minutes?",
                        "{}: scarico dopo quanti minuti di inattività?",
                        i.name
                    );
                    let hint = tr!(
                        "empty or 0: never (llama.cpp's own sleep stays)",
                        "vuoto o 0: mai (resta la sospensione di llama.cpp)"
                    );
                    ctx.ask("ttl", Modal::prompt(&title, hint, &cur.map_or(String::new(), |m| m.to_string())));
                }
            }
            KeyCode::Char('g') => self.ask_gpu(ctx, i),
            _ => return Act::Pass,
        }
        Act::None
    }
}

// -- pieces ----------------------------------------------------------------------------------------

fn state_mark(s: &IState) -> &'static str {
    match s {
        IState::Ready => "●",
        IState::Loading { .. } | IState::Downloading { .. } => "◐",
        IState::Sleeping => "☾",
        IState::Unloaded => "○",
        IState::Failed { .. } => "✖",
        IState::Stopping => "◌",
        IState::Ended { .. } => "■",
        IState::Lost => "⚠",
    }
}

/// Its state as the room shows it (`short`: the tree's narrow column). A server that ended
/// because a stop was asked reads as stopped, not as a crash: on Windows a stop is a kill, and
/// its exit code says 1.
fn state_span(i: &Item, ctx: &Ctx, short: bool) -> Span<'static> {
    let asked = matches!(i.state, IState::Ended { .. })
        && i.kind != Kind::Model
        && ctx.servers.iter().any(|s| s.id == i.server_id && s.stop_was_asked());
    if asked {
        let text = if short { tr!("stopped", "fermato") } else { tr!("stopped on request", "fermato su richiesta") };
        return sp(format!("■ {text}"), bold(tone_color(Tone::Info)));
    }
    let text = if short { state_text(&i.state) } else { i.state.label() };
    sp(format!("{} {}", state_mark(&i.state), text), bold(tone_color(i.state.tone())))
}

/// A state in a few words: the tree's column is narrow.
fn state_text(s: &IState) -> String {
    match s {
        IState::Failed { code: Some(c) } => trf!("failed ({c})", "fallito ({c})"),
        IState::Ended { code: Some(c) } if *c != 0 => trf!("ended ({c})", "terminato ({c})"),
        s => s.label(),
    }
}

fn dev_name(d: Dev) -> String {
    match d {
        Dev::Gpu(n) => format!("GPU{n}"),
        Dev::Gpus => "GPU".into(),
        Dev::Ram => "RAM".into(),
    }
}

/// Bytes, short: "512M", "9.1G".
pub(crate) fn short_size(b: u64) -> String {
    if b < 1 << 30 { format!("{}M", b >> 20) } else { format!("{:.1}G", b as f64 / (1u64 << 30) as f64) }
}

/// Where: this computer's port, or the host.
fn place(i: &Item) -> String {
    match (i.kind, i.host.is_empty()) {
        (Kind::Model, _) => String::new(), // its router's
        (_, false) => format!("@{}", i.host),
        (_, true) => i.endpoint.rsplit_once(':').map_or(i.endpoint.clone(), |(_, p)| format!(":{p}")),
    }
}

/// The GPUs it holds memory on.
fn gpu_cell(i: &Item) -> String {
    let gpus: Vec<String> = i.memory.iter().filter(|m| m.dev != Dev::Ram).map(|m| dev_name(m.dev)).collect();
    if gpus.is_empty() {
        if i.memory.iter().any(|m| m.bytes.is_some()) { "CPU".into() } else { "—".into() }
    } else {
        gpus.join(",")
    }
}

/// Its VRAM: "n/d" when it holds some that no source tells (never 0), "—" when none.
pub(crate) fn vram_cell(i: &Item) -> String {
    let on_gpu: Vec<&fleet::Mem> = i.memory.iter().filter(|m| m.dev != Dev::Ram).collect();
    match i.vram() {
        Some(b) => {
            let mark = if on_gpu.iter().any(|m| m.source != MemSource::Measured) { "≈" } else { "" };
            format!("{mark}{}", short_size(b))
        }
        None if !on_gpu.is_empty() => tr!("n/a", "n/d").into(),
        None => "—".into(),
    }
}

/// Context used of the total, all slots: "21k/32k".
fn ctx_cell(i: &Item) -> String {
    if i.ctx.is_empty() {
        return "—".into();
    }
    let k = |n: u64| if n >= 1000 { format!("{}k", (n + 500) / 1000) } else { n.to_string() };
    let (used, total) = i.ctx.iter().fold((0, 0), |(u, t), c| (u + c.used, t + c.total));
    format!("{}/{}", k(used), k(total))
}

/// Since its last request.
fn idle_cell(i: &Item) -> String {
    match i.idle_s {
        None => "—".into(),
        Some(s) if s < 60 => tr!("now", "ora").into(),
        Some(s) if s < 3600 => format!("{} min", s / 60),
        Some(s) if s < 86_400 => format!("{} h", s / 3600),
        Some(s) => trf!("{} d", "{} g", s / 86_400),
    }
}

const SEGMENTS: [u32; 6] = [SLOT, SRV, CYAN, WOOL, SIDE, LOAD];

/// A device's line of the memory map: its name, a bar with a segment per item, the numbers, who.
pub(crate) fn device_line(d: &Device, f: &Fleet, width: u16) -> Line<'static> {
    let na = tr!("n/a", "n/d");
    let gib = |mib: u64| format!("{:.1}", mib as f64 / 1024.0);
    let name = clip(&d.name.replace("NVIDIA GeForce ", ""), 12);
    let mut spans = vec![sp(format!("{name:<12} "), bold(FG))];
    let who: Vec<String> = d
        .users
        .iter()
        .map(|(k, b)| {
            let item = f.get(k);
            let n = item.map_or(k.clone(), |i| i.name.clone());
            let est = item.is_some_and(|i| {
                i.memory.iter().any(|m| m.dev == d.dev.unwrap_or(Dev::Ram) && m.source != MemSource::Measured)
            });
            format!("{n} {}{}", if est { "≈" } else { "" }, short_size(*b))
        })
        .collect();
    match (d.total_mib, d.used_mib) {
        (Some(total), used) => {
            let bar_w = ((width as usize).saturating_sub(13 + 16) / 2).clamp(10, 40);
            let total_b = (total << 20).max(1) as f64;
            let cells = |b: u64| ((b as f64 / total_b) * bar_w as f64).round() as usize;
            let mut drawn = 0;
            for (n, (_, b)) in d.users.iter().enumerate() {
                let c = cells(*b).max(1).min(bar_w - drawn);
                spans.push(sp("█".repeat(c), st(SEGMENTS[n % SEGMENTS.len()])));
                drawn += c;
            }
            let mine: u64 = d.users.iter().map(|(_, b)| b).sum();
            if let Some(u) = used {
                let others = cells((u << 20).saturating_sub(mine)).min(bar_w - drawn);
                spans.push(sp("▓".repeat(others), st(FAINT)));
                drawn += others;
            }
            spans.push(sp("░".repeat(bar_w - drawn), st(LINE)));
            let used = used.map_or(na.to_string(), gib);
            spans.push(sp(format!(" {used}/{} GiB", gib(total)), st(FG)));
        }
        (None, _) => {
            let free = d.free_mib.map_or(na.to_string(), |m| format!("{} GiB", gib(m)));
            spans.push(sp(trf!("free {free}", "libera {free}"), st(FG)));
        }
    }
    if let Some(b) = d.busy {
        spans.push(sp(format!(" {b}%"), st(DIM)));
    }
    if !who.is_empty() {
        spans.push(sp(format!("  {}", who.join(" · ")), st(DIM)));
    }
    Line::from(spans)
}

/// The model's own lines of its server's log (a router's model: those under its id), the last
/// ones that fit.
fn own_log(frame: &mut Frame, area: Rect, s: &Server, i: &Item) {
    let id: String = i.model_id.chars().take(11).collect();
    let mine: Vec<_> = s.dash.lines.iter().filter(|l| i.kind != Kind::Model || l.actor == id).collect();
    let room = area.height.saturating_sub(2) as usize;
    let lines: Vec<Line> = mine[mine.len().saturating_sub(room)..].iter().map(|l| log_line(l)).collect();
    let lines = if lines.is_empty() { vec![Line::from(sp("—", st(DIM)))] } else { lines };
    let title = if i.kind == Kind::Model {
        trf!("{} · log (this model only)", "{} · log (solo questo modello)", i.name)
    } else {
        trf!("{} · log", "{} · log", i.name)
    };
    frame.render_widget(Paragraph::new(lines).block(panel(&title, DIM)), area);
}

/// The last alerts, newest at the bottom.
fn alerts_pane(frame: &mut Frame, area: Rect) {
    let blk = panel(tr!("alerts (! closes)", "avvisi (! chiude)"), WARN);
    let inner = blk.inner(area);
    frame.render_widget(blk, area);
    let all = alerts::recent(ALERTS_SHOWN);
    let now = unix_now();
    let mut lines: Vec<Line> = all
        .iter()
        .map(|a| {
            Line::from(vec![sp(format!("{:<10} ", ago(now, a.at)), st(DIM)), sp(a.text(), st(tone_color(a.tone())))])
        })
        .collect();
    if lines.is_empty() {
        lines.push(Line::from(sp(tr!("no alerts so far", "nessun avviso finora"), st(DIM))));
    }
    let skip = lines.len().saturating_sub(inner.height as usize);
    frame.render_widget(Paragraph::new(lines.split_off(skip)), inner);
}

impl Screen for ControlRoom {
    fn title(&self) -> String {
        tr!("control room", "sala controllo").into()
    }

    fn keys(&self, ctx: &Ctx) -> Vec<Key> {
        let f = Self::fleet(ctx);
        let mut k = vec![];
        let sel = self.selected(&f);
        if self.test.is_some() {
            return vec![(KeyCode::Esc, "esc", tr!("close the try", "chiudi prova"))];
        }
        if let Some(i) = sel {
            k.push((KeyCode::Enter, tr!("enter", "invio"), "dashboard"));
            if i.kind == Kind::Model {
                k.extend([
                    (KeyCode::Char('l'), "l", tr!("load", "carica")),
                    (KeyCode::Char('u'), "u", tr!("unload", "scarica")),
                    (KeyCode::Char('p'), "p", if i.pinned { tr!("unpin", "sblocca") } else { tr!("pin", "fissa") }),
                ]);
            } else {
                k.push((KeyCode::Char('s'), "s", tr!("stop", "ferma")));
            }
            k.push((KeyCode::Char('r'), "r", tr!("restart", "riavvia")));
        }
        k.push((KeyCode::Char('a'), "a", tr!("start…", "avvia…")));
        if ctx.servers.iter().any(Server::running) {
            k.push((KeyCode::Char('S'), "S", tr!("stop all", "ferma tutti")));
        }
        if ctx.servers.iter().any(|s| !s.running()) {
            k.push((KeyCode::Char('x'), "x", tr!("clear the ended", "togli i terminati")));
        }
        k.push((KeyCode::Esc, "esc", tr!("back", "indietro")));
        k
    }

    fn more_keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::Up, "↑↓", tr!("pick a server or a model", "scegli un server o un modello")),
            (KeyCode::Char('['), "[ ]", tr!("previous / next server", "server precedente / successivo")),
            (
                KeyCode::Char('l'),
                "l / u",
                tr!(
                    "load / unload a router's model (asks when it's serving)",
                    "carica / scarica un modello del router (chiede se sta servendo)"
                ),
            ),
            (
                KeyCode::Char('r'),
                "r",
                tr!("restart (a router's model: unload and load)", "riavvia (un modello del router: scarica e carica)"),
            ),
            (
                KeyCode::Char('s'),
                "s",
                tr!("stop the server (a second s kills)", "ferma il server (un secondo s lo uccide)"),
            ),
            (KeyCode::Char('S'), "S", tr!("stop all (asks, lists them)", "ferma tutti (chiede, li elenca)")),
            (
                KeyCode::Char('a'),
                "a",
                tr!(
                    "start another model: will it fit? what to unload first",
                    "avvia un altro modello: ci sta? cosa scaricare prima"
                ),
            ),
            (KeyCode::Char('k'), "k", tr!("keep running on quit", "lascia attivo all'uscita")),
            (KeyCode::Char('c'), "c", tr!("copy the URL", "copia l'URL")),
            (KeyCode::Char('t'), "t", tr!("try it", "prova")),
            (KeyCode::Char('e'), "e", tr!("edit its preset or profile", "modifica il suo preset o profilo")),
            (
                KeyCode::Char('p'),
                "p",
                tr!(
                    "pin a router's model (loaded again if unloaded)",
                    "fissa un modello del router (ricaricato se scaricato)"
                ),
            ),
            (
                KeyCode::Char('i'),
                "i",
                tr!(
                    "unload a router's model after N idle minutes",
                    "scarica un modello del router dopo N minuti di inattività"
                ),
            ),
            (KeyCode::Char('g'), "g", tr!("the GPUs of a router's model", "le GPU di un modello del router")),
            (KeyCode::Char('h'), "h", tr!("history: 24 h, 7 d, 30 d", "storico: 24 h, 7 g, 30 g")),
            (KeyCode::Char('!'), "!", tr!("the last alerts", "gli ultimi avvisi")),
            (KeyCode::Char('x'), "x", tr!("clear the servers that ended", "togli i server terminati")),
        ]
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect, ctx: &Ctx) {
        let f = Self::fleet(ctx);
        self.follow(&f);
        let mem_h = f.devices.len() as u16 + 2;
        let bottom_h = (area.height / 3).clamp(7, 12);
        let [top, mem, tree, bottom] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(mem_h),
            Constraint::Min(5),
            Constraint::Length(bottom_h),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(self.totals(&f, ctx, top.width)), top);
        self.memory(frame, mem, &f);
        if f.items.is_empty() {
            let mut t = vec![
                Line::from(sp(tr!("no servers running", "nessun server in esecuzione"), st(WARN))),
                Line::from(sp(
                    tr!(
                        "a starts one here (the planner checks the memory first); in a dashboard esc leaves it in the background",
                        "a ne avvia uno da qui (prima il pianificatore guarda la memoria); nella dashboard esc lo lascia in background"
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
                t.insert(1, Line::from(sp(format!("{} {msg}", spinner()), st(LOAD))));
            }
            let r = Rect { y: tree.y + 1, height: tree.height.saturating_sub(1) + bottom.height, ..tree };
            frame.render_widget(Paragraph::new(t).wrap(ratatui::widgets::Wrap { trim: true }), r);
            return;
        }
        self.tree(frame, tree, &f, ctx);
        self.bottom(frame, bottom, &f, ctx);
        if let Some(i) = self.selected(&f)
            && let Some(s) = Self::server(ctx, i)
            && let Some(note) = quit_note(s)
            && self.test.is_none()
        {
            // what quitting does to it, on the tree's bottom border
            let w = len(&note.content) as u16;
            let r =
                Rect { x: tree.right().saturating_sub(w + 2), y: tree.bottom().saturating_sub(1), width: w, height: 1 };
            frame.render_widget(Paragraph::new(Line::from(note)), r);
        }
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if let Ev::Answer(tag, a) = ev {
            return self.answer(tag, a, ctx);
        }
        if self.test.is_some() && matches!(key(ev), Some(KeyCode::Esc | KeyCode::Char('q'))) {
            self.test = None;
            return Act::None;
        }
        let f = Self::fleet(ctx);
        self.follow(&f);
        if let Some(hit) = self.list.on(ev) {
            self.sel_key = self.keys.get(self.list.sel).cloned();
            if let Hit::Open(n) = hit
                && let Some(s) = f.items.get(n).and_then(|i| Self::server(ctx, i))
            {
                return Act::Push(screen_of(s));
            }
            return Act::None;
        }
        let Some(code) = key(ev) else { return Act::Pass };
        if matches!(code, KeyCode::Esc | KeyCode::Char('q')) {
            return Act::Pass;
        }
        self.key(code, ctx)
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        {
            let f = Self::fleet(ctx);
            // the selected router model's slots: read for us while it's selected and the room on top
            let want = self
                .selected(&f)
                .filter(|i| i.kind == Kind::Model && i.host.is_empty())
                .map(|i| (i.server_id, i.model_id.clone()));
            ctx.watch(want);
            // the models' GPUs from their presets, read again after a change (or back from a screen)
            if let Some(g) = answer(&mut self.gpus_task) {
                self.gpus = Some(g);
            }
            if self.gpus.is_none() && self.gpus_task.is_none() {
                let state = ctx.state.clone();
                self.gpus_task = Some(Task::once(move || Self::read_gpus(&state)));
            }
        }
        if let Some((_, t)) = self.test.as_mut() {
            t.poll();
        }
        if let Some(found) = answer(&mut self.scanning) {
            self.offer_models(found, ctx);
        }
        if let Some(e) = answer(&mut self.estimating) {
            return self.planned(ctx, e);
        }
        if let Some((start, v)) = self.decided.take() {
            let f = Self::fleet(ctx);
            return self.verdict(ctx, &f, start, v);
        }
        match answer(&mut self.job) {
            Some(Ok(m)) => {
                ctx.toast(format!("✓ {m}"), OK);
                if let Some(start) = self.then_start.take() {
                    return self.launch(ctx, start);
                }
            }
            Some(Err(e)) => {
                self.then_start = None;
                ctx.error(e);
            }
            None => {}
        }
        if let Some(h) = answer(&mut self.history_task) {
            self.history = h;
        }
        if matches!(self.pane, Pane::History(_))
            && self.history_task.is_none()
            && self.history_at.is_none_or(|t| t.elapsed() >= HISTORY_EVERY)
        {
            let span = match self.pane {
                Pane::History(s) => s,
                _ => HSpan::Day,
            };
            self.history_at = Some(Instant::now());
            self.history_task = Some(Task::once(move || history::summary(&history::dir(), unix_now(), span)));
        }
        let f = Self::fleet(ctx);
        // a sparkline sample a second
        if self.sampled.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            self.sampled = Some(Instant::now());
            for i in &f.items {
                let r = self.rates.entry(i.key.clone()).or_default();
                r.push_back(i.gen_tps.now.unwrap_or(0.0));
                if r.len() > SPARK {
                    r.pop_front();
                }
            }
            self.rates.retain(|k, _| f.get(k).is_some());
        }
        if let Some((id, _)) = &self.test
            && !ctx.servers.iter().any(|s| s.id == *id)
        {
            self.test = None;
        }
        Act::None
    }

    fn resume(&mut self, _ctx: &mut Ctx) {
        (self.gpus, self.gpus_task) = (None, None); // presets and profiles may have changed meanwhile
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::Mem;

    fn item(key: &str, kind: Kind, mem: Vec<Mem>) -> Item {
        Item { key: key.into(), name: key.into(), kind, memory: mem, ..Item::default() }
    }

    #[test]
    fn memory_never_shows_zero_for_unknown() {
        let unknown = item("w", Kind::Server, vec![Mem { dev: Dev::Gpus, bytes: None, source: MemSource::Process }]);
        assert_eq!(vram_cell(&unknown), "n/d");
        let none =
            item("cpu", Kind::Server, vec![Mem { dev: Dev::Ram, bytes: Some(1 << 30), source: MemSource::Process }]);
        assert_eq!((vram_cell(&none), gpu_cell(&none)), ("—".to_string(), "CPU".to_string()));
        let measured =
            item("m", Kind::Model, vec![Mem { dev: Dev::Gpu(1), bytes: Some(9 << 29), source: MemSource::Measured }]);
        assert_eq!((vram_cell(&measured), gpu_cell(&measured)), ("4.5G".to_string(), "GPU1".to_string()));
        let process =
            item("p", Kind::Server, vec![Mem { dev: Dev::Gpu(0), bytes: Some(300 << 20), source: MemSource::Process }]);
        assert_eq!(vram_cell(&process), "≈300M", "not measured by llama.cpp: marked");
        let ram = Device { dev: Some(Dev::Ram), name: "RAM".into(), ..Device::default() };
        let line = device_line(&ram, &Fleet::default(), 80);
        let text: String = line.spans.iter().map(|s| s.content.to_string()).collect();
        assert!(text.contains("libera n/d"), "{text}");
    }

    #[test]
    fn cells_of_a_model() {
        let mut i = item("1/coder", Kind::Model, vec![]);
        i.model_id = "coder".into();
        i.ctx = vec![fleet::SlotCtx { used: 20_800, total: 32_768, busy: true }];
        i.idle_s = Some(125);
        assert_eq!((ctx_cell(&i), idle_cell(&i), place(&i)), ("21k/33k".into(), "2 min".into(), String::new()));
        i.idle_s = Some(5);
        assert_eq!(idle_cell(&i), "ora");
        let s = Item { endpoint: "127.0.0.1:8081".into(), ..Item::default() };
        assert_eq!(place(&s), ":8081");
        let r = Item { host: "box".into(), ..Item::default() };
        assert_eq!(place(&r), "@box");
        assert_eq!(state_mark(&IState::Failed { code: None }), "✖");
        assert_eq!(state_text(&IState::Failed { code: Some(1) }), "fallito (1)");
        assert_eq!(state_text(&IState::Ended { code: Some(0) }), "terminato");
        assert_eq!(dev_name(Dev::Gpus), "GPU");
    }
}
