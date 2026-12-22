//! The benchmark screen: llama-bench on one model and preset (see `crate::bench`), the history of
//! that model's quantizations, and two comparisons of it: each setup across llama.cpp builds (did
//! an update make it slower?) and the quantizations and presets side by side on their newest
//! build. `SpecBench`: the same model served with and without speculative decoding.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, MouseButton, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use super::widgets::{List, Zones, buttons, click, hms, key, panel, spinner};
use super::{Act, Ctx, Ev, Key, Screen, Task};
use crate::arena::{self, End, Msg, Target};
use crate::bench::*;
use crate::common::*;
use crate::installs::Install;
use crate::preset::base_alias;
use crate::server::{self, Server};

enum Msg2 {
    Line(String),
    Done(Result<Record, String>),
}

/// What the lower panel shows (tab cycles them).
const VIEWS: [crate::lang::Text; 3] =
    [["history", "storico"], ["across builds", "tra build"], ["quantizations · presets", "quantizzazioni · preset"]];

/// Runs llama-bench for one model + preset and shows the history of that model's quantizations.
pub struct Bench {
    model: PathBuf,
    inst: Option<Install>,
    args: Vec<String>, // what the command line shows
    name: String,      // the preset measured
    preset: Preset,
    task: Option<Task<Msg2>>,
    cancel: Arc<AtomicBool>,
    last: String,
    error: String,
    rows: Vec<Record>,
    setups: Vec<Setup>, // this model's family, grouped (see `bench::compare`)
    view: usize,
    tabs: Zones<usize>,
    list: List,
    warned: bool, // the first tick: a word on the other servers
}

impl Bench {
    pub fn new(ctx: &Ctx, model: &Path, p: &Preset) -> Self {
        let mut b = Self {
            model: model.into(),
            inst: ctx.hw.inst.clone(),
            args: params(p),
            name: crate::preset::preset_name(&ctx.state, model),
            preset: p.clone(),
            task: None,
            cancel: Arc::new(AtomicBool::new(false)),
            last: String::new(),
            error: String::new(),
            rows: vec![],
            setups: vec![],
            view: 0,
            tabs: Zones::default(),
            list: List::new(0),
            warned: false,
        };
        b.reload();
        b.run();
        b
    }

    fn reload(&mut self) {
        let base = base_alias(&self.model);
        let all = history();
        self.setups = compare(&all).into_iter().filter(|s| s.family == base).collect();
        self.rows = all.into_iter().rev().filter(|r| base_alias(Path::new(&r.model)) == base).collect();
    }

    fn run(&mut self) {
        let Some(inst) = self.inst.clone() else {
            self.error = tr!("no active llama.cpp install", "nessuna installazione di llama.cpp attiva").into();
            return;
        };
        self.error.clear();
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        let model = self.model.clone();
        let (name, p) = (self.name.clone(), self.preset.clone());
        self.task = Some(Task::spawn(move |tx| {
            let mut progress = |l: String| {
                let _ = tx.send(Msg2::Line(l));
            };
            // layers on auto are fitted first; the record keeps the preset and the build
            let rec = measure_preset(&inst, &model, &name, &p, &cancel, &mut progress);
            let _ = tx.send(Msg2::Done(rec));
        }));
    }

    fn set_view(&mut self, v: usize) {
        self.view = v % VIEWS.len();
        self.list = List::new(0);
    }

    /// The history, newest first.
    fn history_rows(&self) -> (Vec<&'static str>, Vec<Vec<Span<'static>>>) {
        let rows = self
            .rows
            .iter()
            .map(|r| {
                let mine = r.model == ps(&self.model);
                vec![
                    cell(r.date.clone()),
                    sp(fname(&r.model).to_string(), if mine { bold(FG) } else { st(FG) }),
                    cell(r.install.clone()),
                    sp(if r.args.is_empty() { "(default)".into() } else { r.args.clone() }, st(DIM)),
                    sp(format!("{:.1}", r.pp), bold(SRV)),
                    sp(format!("{:.1}", r.tg), bold(SLOT)),
                ]
            })
            .collect();
        let head = vec![
            tr!("date", "data"),
            tr!("model", "modello"),
            tr!("install", "installazione"),
            tr!("parameters", "parametri"),
            "pp512 t/s",
            "tg128 t/s",
        ];
        (head, rows)
    }

    /// Each setup on each build it ran on, with the change from the build before.
    fn build_rows(&self) -> (Vec<&'static str>, Vec<Vec<Span<'static>>>) {
        let mut rows = vec![];
        for s in &self.setups {
            for (j, r) in s.rows.iter().enumerate() {
                let before = j.checked_sub(1).map(|k| &s.rows[k]);
                let (quant, preset) =
                    if j == 0 { (s.quant.clone(), s.preset.clone()) } else { (String::new(), String::new()) };
                let mine = s.model == ps(&self.model);
                rows.push(vec![
                    sp(quant, if mine { bold(FG) } else { st(FG) }),
                    sp(preset, st(DIM)),
                    cell(r.build.clone()),
                    sp(r.runs.to_string(), st(DIM)),
                    sp(format!("{:.1}", r.pp), bold(SRV)),
                    before.map_or(sp("—", st(FAINT)), |b| arrow(pct(b.pp, r.pp))),
                    sp(format!("{:.1}", r.tg), bold(SLOT)),
                    before.map_or(sp("—", st(FAINT)), |b| arrow(pct(b.tg, r.tg))),
                ]);
            }
        }
        let head = vec![
            tr!("quant", "quant"),
            "preset",
            "build",
            tr!("runs", "prove"),
            "pp512 t/s",
            "Δ pp",
            "tg128 t/s",
            "Δ tg",
        ];
        (head, rows)
    }

    /// The setups on their newest build, against this model's own (the reference, ●).
    fn quant_rows(&mut self) -> (Vec<&'static str>, Vec<Vec<Span<'static>>>) {
        let family = base_alias(&self.model);
        let latest = latest(&self.setups, &family);
        let me = ps(&self.model);
        let reference = latest
            .iter()
            .position(|(s, _)| s.model == me && s.preset == self.name)
            .or_else(|| latest.iter().position(|(s, _)| s.model == me));
        self.list.mark = reference;
        let top_pp = latest.iter().map(|(_, r)| r.pp).fold(0.0, f64::max);
        let top_tg = latest.iter().map(|(_, r)| r.tg).fold(0.0, f64::max);
        let gauge = |v: f64, top: f64, color: u32| {
            let n = if top > 0.0 { (v / top * 10.0).round() as usize } else { 0 };
            sp(format!("{v:>7.1} {}", "━".repeat(n)), st(color))
        };
        let rows = latest
            .iter()
            .map(|(s, r)| {
                let against = |f: fn(&Row) -> f64| match reference {
                    Some(k) if s.model != latest[k].0.model || s.args != latest[k].0.args => {
                        arrow(pct(f(latest[k].1), f(r)))
                    }
                    Some(_) => sp(tr!("reference", "riferimento"), st(DIM)),
                    None => sp("—", st(FAINT)),
                };
                vec![
                    sp(s.quant.clone(), if s.model == me { bold(FG) } else { st(FG) }),
                    sp(s.preset.clone(), st(DIM)),
                    cell(r.build.clone()),
                    gauge(r.pp, top_pp, SRV),
                    gauge(r.tg, top_tg, SLOT),
                    against(|r| r.tg),
                ]
            })
            .collect();
        let head =
            vec![tr!("quant", "quant"), "preset", "build", "pp512 t/s", "tg128 t/s", tr!("Δ tg vs ●", "Δ tg vs ●")];
        (head, rows)
    }

    /// This model's preset on its newest build against the build before, when it ran on two.
    fn update_line(&self) -> Option<Line<'static>> {
        let me = ps(&self.model);
        let mine = |s: &&Setup| s.model == me;
        let s = self.setups.iter().filter(mine).find(|s| s.preset == self.name).or(self.setups.iter().find(mine))?;
        let (pp, tg) = s.change()?;
        let [.., before, now] = &s.rows[..] else { return None };
        Some(Line::from(vec![
            sp(trf!("{} → {}: ", "{} → {}: ", before.build, now.build), st(DIM)),
            sp("pp ", st(DIM)),
            arrow(pp),
            sp(" · tg ", st(DIM)),
            arrow(tg),
        ]))
    }

    /// What the lower panel says when its view has nothing to show.
    fn empty_note(&self) -> &'static str {
        match self.view {
            1 if self.setups.iter().all(|s| s.rows.len() < 2) => tr!(
                "each setup ran on one build only: measure again after updating llama.cpp to see the change",
                "ogni configurazione ha girato su una sola build: misura di nuovo dopo un aggiornamento di llama.cpp"
            ),
            2 if self.setups.len() < 2 => tr!(
                "one setup only: measure another quantization or preset of this model to compare them",
                "una sola configurazione: misura un'altra quantizzazione o un altro preset del modello per confrontarli"
            ),
            _ => "",
        }
    }
}

/// A change in tokens/s: ▲ faster, ▼ slower, ≈ within 2% (noise).
fn arrow(pct: f64) -> Span<'static> {
    if pct.abs() < 2.0 {
        sp(format!("≈ {pct:+.1}%"), st(DIM))
    } else if pct > 0.0 {
        sp(format!("▲ {pct:+.1}%"), bold(OK))
    } else {
        sp(format!("▼ {pct:+.1}%"), bold(ERR))
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed); // leaving the screen stops llama-bench
    }
}

impl Screen for Bench {
    fn title(&self) -> String {
        "benchmark".into()
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        let tab = (KeyCode::Tab, "tab", tr!("view", "vista"));
        if self.task.is_some() {
            vec![tab, (KeyCode::Esc, "esc", tr!("cancel", "annulla"))]
        } else {
            vec![(KeyCode::Char('r'), "r", tr!("again", "ripeti")), tab, (KeyCode::Esc, "esc", tr!("back", "indietro"))]
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let [top, tabs, hist] =
            Layout::vertical([Constraint::Length(7), Constraint::Length(1), Constraint::Fill(1)]).areas(area);
        let shown = self.inst.as_ref().map_or(String::new(), |i| shell_join(&command(i, &self.model, &self.args)));
        let mut t = vec![Line::from(sp(short(&shown), st(DIM))), Line::default()];
        t.push(if !self.error.is_empty() {
            Line::from(sp(format!("✖ {}", self.error), bold(ERR)))
        } else if self.task.is_some() {
            Line::from(vec![
                sp(trf!("{} llama-bench running… ", "{} llama-bench in corso… ", spinner()), bold(WARN)),
                sp(clip(&self.last, 100), st(DIM)),
            ])
        } else {
            match self.rows.first() {
                Some(r) => Line::from(sp(format!("✓ pp512 {:.1} tok/s · tg128 {:.1} tok/s", r.pp, r.tg), bold(OK))),
                None => Line::default(),
            }
        });
        if let Some(line) = self.update_line() {
            t.push(line);
        }
        let blk = panel(&format!("benchmark · {}", fname(&ps(&self.model))), LOAD);
        let inner = blk.inner(top);
        f.render_widget(blk, top);
        f.render_widget(Paragraph::new(t).wrap(Wrap { trim: false }), inner);
        let items: Vec<(&str, bool)> =
            VIEWS.iter().enumerate().map(|(i, v)| (crate::lang::pick(*v), i == self.view)).collect();
        self.tabs.clear();
        for (i, r) in buttons(f, tabs, &items, SLOT, ctx).into_iter().enumerate() {
            self.tabs.add(r, i);
        }
        let title = match self.view {
            0 => tr!(
                "history · same quantizations and settings side by side",
                "storico · stesse quantizzazioni e impostazioni a confronto"
            ),
            1 => tr!(
                "each setup across llama.cpp builds · change from the build before",
                "ogni configurazione tra le build di llama.cpp · variazione dalla build precedente"
            ),
            _ => tr!(
                "quantizations and presets on their newest build · ● this model",
                "quantizzazioni e preset sulla build più recente · ● questo modello"
            ),
        };
        let blk = panel(title, SLOT);
        let inner = blk.inner(hist);
        f.render_widget(blk, hist);
        let (head, rows) = match self.view {
            0 => self.history_rows(),
            1 => self.build_rows(),
            _ => self.quant_rows(),
        };
        if self.view != 2 {
            self.list.mark = None;
        }
        let note = self.empty_note();
        let list_area = if note.is_empty() {
            inner
        } else {
            let [list, foot] = Layout::vertical([Constraint::Fill(1), Constraint::Length(2)]).areas(inner);
            f.render_widget(Paragraph::new(sp(note, st(CYAN))).wrap(Wrap { trim: true }), foot);
            list
        };
        self.list.draw(f, list_area, &head, rows, ctx);
    }

    fn on(&mut self, ev: &Ev, _ctx: &mut Ctx) -> Act {
        if let Some(p) = click(ev)
            && let Some(i) = self.tabs.at(p)
        {
            self.set_view(i);
            return Act::None;
        }
        if self.list.on(ev).is_some() {
            return Act::None;
        }
        match key(ev) {
            Some(KeyCode::Char('r')) if self.task.is_none() => self.run(),
            Some(KeyCode::Tab) => self.set_view(self.view + 1),
            Some(KeyCode::BackTab) => self.set_view(self.view + VIEWS.len() - 1),
            _ => return Act::Pass,
        }
        Act::None
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if !std::mem::replace(&mut self.warned, true) {
            super::tune::warn_others(ctx);
        }
        let Some(t) = self.task.as_mut() else { return Act::None };
        let (msgs, done) = (t.poll(), t.done);
        for m in msgs {
            match m {
                Msg2::Line(l) => self.last = l,
                Msg2::Done(Ok(_)) => {
                    self.reload();
                    ctx.toast(tr!("✓ benchmark saved to the history", "✓ benchmark salvato nello storico"), OK);
                    crate::tui::notify(tr!("benchmark finished", "benchmark finito"));
                }
                Msg2::Done(Err(e)) => {
                    crate::tui::notify(tr!("benchmark failed", "benchmark non riuscito"));
                    self.error = e;
                }
            }
        }
        if done {
            self.task = None;
        }
        Act::None
    }
}

// -- speculative decoding: with and without ---------------------------------------------------------

/// The model served twice, one run after the other: with the preset's speculative decoding, then
/// without; the same prompt (`bench::SPEC_PROMPT`) to each, and the speedup. Each run starts its
/// own llama-server (listed among the running servers meanwhile) and stops it after.
pub struct SpecBench {
    model: PathBuf,
    presets: [Preset; 2], // with, without
    run: usize,           // the run under way (2 = both done)
    server: Option<u64>,  // its server's Server::id
    since: Instant,       // when that server started
    stopping: bool,       // its answer is in: the server is stopping
    give_up: bool,        // the first run failed: no second one
    task: Option<Task<Msg>>,
    pieces: u64,
    results: [Option<Result<End, String>>; 2],
}

/// Minutes a model may take to load before the run gives up.
const LOAD_LIMIT: u64 = 10;

impl SpecBench {
    pub fn new(model: &Path, p: &Preset) -> Self {
        let mut p0 = crate::preset::defaults(model); // every key, as the launch reads them
        p0.extend(p.clone());
        let off = without_draft(&p0);
        Self {
            model: model.into(),
            presets: [p0, off],
            run: 0,
            server: None,
            since: Instant::now(),
            stopping: false,
            give_up: false,
            task: None,
            pieces: 0,
            results: [None, None],
        }
    }

    fn done(&self) -> bool {
        self.run >= 2
    }

    /// The run's answer is in (or it failed): stop its server; a failed first run ends it all.
    fn ended(&mut self, r: Result<End, String>, ctx: &mut Ctx) {
        let failed = r.is_err();
        self.results[self.run] = Some(r);
        self.task = None;
        if let Some(s) = self.server.and_then(|id| ctx.servers.iter_mut().find(|s| s.id == id)) {
            s.stop();
        }
        self.stopping = true;
        // without a working "with", "without" compares nothing
        self.give_up = failed && self.run == 0;
    }

    /// The server of the run under way is gone: forget it, on to the next run.
    fn next(&mut self, ctx: &mut Ctx) {
        if let Some(id) = self.server.take() {
            ctx.servers.retain(|s| s.id != id);
        }
        self.stopping = false;
        self.run = if self.give_up { 2 } else { self.run + 1 };
        if self.done() {
            crate::tui::notify(tr!("speculative benchmark finished", "benchmark speculative finito"));
        }
    }

    fn start(&mut self, ctx: &mut Ctx) {
        let Some(inst) = ctx.hw.inst.clone() else {
            self.results[self.run] =
                Some(Err(tr!("no active llama.cpp install", "nessuna installazione di llama.cpp attiva").into()));
            self.run = 2;
            return;
        };
        if self.run == 0 {
            super::tune::warn_others(ctx);
        }
        let launch = server::model_launch(&inst, &ctx.hw.version, &self.model, &self.presets[self.run]);
        match Server::start(&launch, vec![]) {
            Ok(s) => {
                self.server = Some(s.id);
                ctx.servers.push(s);
                self.since = Instant::now();
                self.pieces = 0;
            }
            Err(e) => {
                self.results[self.run] = Some(Err(e));
                self.run = 2;
            }
        }
    }

    /// Leaving: the run's server stops (dropped from the list, which stops it).
    fn leave(&mut self, ctx: &mut Ctx) -> Act {
        self.task = None;
        if let Some(id) = self.server.take() {
            ctx.servers.retain(|s| s.id != id);
        }
        Act::Pop
    }

    fn line(&self, i: usize) -> Line<'static> {
        let label = if i == 0 { tr!("with      ", "con       ") } else { tr!("without   ", "senza     ") };
        let mut spans = vec![sp(label, bold(FG))];
        match &self.results[i] {
            Some(Ok(e)) => {
                spans.push(sp(format!("✓ {:.1} tok/s", e.tps), bold(SLOT)));
                spans.push(sp(trf!(" · {} tokens", " · {} token", e.tokens), st(DIM)));
                if let Some((n, ok)) = e.drafted.filter(|d| d.0 > 0) {
                    spans.push(sp(
                        trf!(" · drafts accepted {}% ({ok}/{n})", " · draft accettati {}% ({ok}/{n})", ok * 100 / n),
                        st(DIM),
                    ));
                }
            }
            Some(Err(e)) => spans.push(sp(format!("✖ {e}"), bold(ERR))),
            None if i != self.run || self.done() => spans.push(sp("—", st(FAINT))),
            None if self.task.is_some() => spans
                .push(sp(trf!("{} answering… {} tokens", "{} risponde… {} token", spinner(), self.pieces), st(WARN))),
            None => spans.push(sp(
                trf!(
                    "{} loading the model… {}",
                    "{} caricamento del modello… {}",
                    spinner(),
                    hms(self.since.elapsed().as_secs())
                ),
                st(WARN),
            )),
        }
        Line::from(spans)
    }
}

/// The speedup from `without` to `with`, in words.
pub(crate) fn verdict(with: &End, without: &End) -> (String, u32) {
    if without.tps <= 0.0 {
        return (String::new(), DIM);
    }
    let x = with.tps / without.tps;
    if x >= 1.05 {
        (
            trf!("speedup ×{x:.2}: speculative decoding helps", "accelerazione ×{x:.2}: lo speculative decoding aiuta"),
            OK,
        )
    } else if x > 0.95 {
        (trf!("×{x:.2}: about the same", "×{x:.2}: più o meno uguale"), WARN)
    } else {
        (
            trf!(
                "×{x:.2}: slower · try a smaller draft, fewer draft tokens or --spec-type ngram-mod",
                "×{x:.2}: più lento · prova un draft più piccolo, meno token draft o --spec-type ngram-mod"
            ),
            ERR,
        )
    }
}

impl Screen for SpecBench {
    fn title(&self) -> String {
        tr!("speculative benchmark", "benchmark speculative").into()
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        if self.done() {
            vec![(KeyCode::Char('r'), "r", tr!("again", "ripeti")), (KeyCode::Esc, "esc", tr!("back", "indietro"))]
        } else {
            vec![(KeyCode::Esc, "esc", tr!("cancel", "annulla"))]
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, _ctx: &Ctx) {
        let p = &self.presets[0];
        let draft = p
            .get("draft")
            .filter(|d| !d.is_empty())
            .map_or(tr!("none", "nessuno").to_string(), |d| fname(d).to_string());
        let kind = p.get("spec_type").filter(|t| !t.is_empty()).map_or("draft-simple / auto".to_string(), Clone::clone);
        let mut t = vec![
            Line::from(vec![
                sp(tr!("draft model  ", "modello draft  "), st(DIM)),
                sp(draft, bold(FG)),
                sp(format!("   --spec-type {kind}"), st(DIM)),
            ]),
            Line::from(sp(
                tr!(
                    "the same prompt, temperature 0, 256 tokens; each run starts llama-server alone and stops it after",
                    "lo stesso prompt, temperatura 0, 256 token; ogni prova avvia llama-server da solo e poi lo ferma"
                ),
                st(DIM),
            )),
            Line::default(),
            self.line(0),
            self.line(1),
            Line::default(),
        ];
        if let [Some(Ok(with)), Some(Ok(without))] = &self.results {
            let (msg, color) = verdict(with, without);
            t.push(Line::from(sp(msg, bold(color))));
        }
        let blk = panel(&format!("speculative decoding · {}", fname(&ps(&self.model))), SIDE);
        f.render_widget(Paragraph::new(t).wrap(Wrap { trim: false }).block(blk), area);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        let right_click = matches!(ev, Ev::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Right));
        if right_click || matches!(key(ev), Some(KeyCode::Esc | KeyCode::Char('q'))) {
            return self.leave(ctx);
        }
        match key(ev) {
            Some(KeyCode::Char('r')) if self.done() => {
                (self.run, self.results, self.give_up) = (0, [None, None], false);
                Act::None
            }
            _ => Act::Pass,
        }
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if self.done() {
            return Act::None;
        }
        let Some(id) = self.server else {
            self.start(ctx);
            return Act::None;
        };
        let Some(s) = ctx.servers.iter().find(|s| s.id == id) else {
            // gone from the list (stopped from elsewhere)
            if !self.stopping {
                self.ended(Err(tr!("the server was stopped", "il server è stato fermato").into()), ctx);
            }
            self.next(ctx);
            return Act::None;
        };
        if self.stopping {
            if !s.running() {
                self.next(ctx);
            }
            return Act::None;
        }
        if let Some(t) = self.task.as_mut() {
            let (msgs, over) = (t.poll(), t.done);
            let mut outcome = None;
            for m in msgs {
                match m {
                    Msg::Text(_) | Msg::Thinking(_) => self.pieces += 1,
                    Msg::End(e) => outcome = Some(Ok(e)),
                    Msg::Err(e) => outcome = Some(Err(e)),
                    Msg::First(_) => {}
                }
            }
            if outcome.is_none() && over {
                outcome = Some(Err(tr!("interrupted", "interrotto").into()));
            }
            if let Some(r) = outcome {
                self.ended(r, ctx);
            }
            return Act::None;
        }
        if !s.running() {
            let why = server::last_error(s.log_path());
            let why = if why.is_empty() { tr!("the server ended", "il server è terminato").to_string() } else { why };
            self.ended(Err(why), ctx);
        } else if s.dash.m.health == "ok" {
            let t = Target { base: s.base.clone(), key: s.api_key.clone(), ..Target::default() };
            self.task = Some(Task::spawn(move |tx| {
                arena::stream(&t, &spec_options(), SPEC_PROMPT, &mut |m| tx.send(m).is_ok())
            }));
        } else if self.since.elapsed().as_secs() > LOAD_LIMIT * 60 {
            let msg = trf!("not ready after {LOAD_LIMIT} minutes", "non pronto dopo {LOAD_LIMIT} minuti");
            self.ended(Err(msg), ctx);
        }
        Act::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::tests::{Harness, ctx};

    #[test]
    fn bench_args_and_results() {
        let p: Preset = [
            ("ngl", "all"),
            ("fa", "on"),
            ("ctk", "q8_0"),
            ("ctv", "f16"),
            ("threads", "-1"),
            ("device", "Vulkan0,Vulkan1"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        assert_eq!(params(&p), ["-ngl", "999", "-fa", "on", "-ctk", "q8_0", "-dev", "Vulkan0/Vulkan1"]);
        let lines = [
            r#"{"n_prompt": 512, "n_gen": 0, "avg_ts": 22798.6}"#.to_string(),
            r#"{"n_prompt": 0, "n_gen": 128, "avg_ts": 775.6}"#.to_string(),
        ];
        assert_eq!(parse(&lines), Some((22798.6, 775.6)));
        assert_eq!(parse(&lines[..1]), None);
    }

    fn record(model: &str, build: &str, preset: &str, pp: f64, tg: f64) -> Record {
        Record {
            date: "2026-12-18 10:00:00".into(),
            model: model.into(),
            install: "rel".into(),
            args: format!("-p {preset}"),
            pp,
            tg,
            preset: preset.into(),
            build: build.into(),
        }
    }

    #[test]
    fn comparisons_across_builds_and_quantizations() {
        let q4 = "/m/Arena-7B-Q4_K_M.gguf";
        let q8 = "/m/Arena-7B-Q8_0.gguf";
        let lines: Vec<String> = [
            record(q4, "b100", "normal", 1000.0, 40.0),
            record(q4, "b200", "normal", 1000.0, 30.0), // slower after the update
            record(q8, "b200", "max", 800.0, 25.0),
        ]
        .iter()
        .map(|r| serde_json::to_string(r).unwrap())
        .collect();
        // appended: other tests may write the same history (their models are others)
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(history_path()).unwrap();
        std::io::Write::write_all(&mut f, format!("{}\n", lines.join("\n")).as_bytes()).unwrap();
        let c = ctx(); // its install's llama-bench doesn't exist: the run fails, the history stays
        let mut h = Harness::new(Box::new(Bench::new(&c, Path::new(q4), &Preset::new())), c);
        h.tick();
        h.key(KeyCode::Tab);
        let screen = h.draw();
        assert!(screen.contains("tra build") && screen.contains("b100") && screen.contains("b200"), "{screen}");
        assert!(screen.contains("▼ -25.0%"), "{screen}");
        assert!(screen.contains("b100 → b200: pp ≈ +0.0% · tg ▼ -25.0%"), "the update made it slower: {screen}");
        h.key(KeyCode::Tab);
        let screen = h.draw();
        assert!(screen.contains("Q8_0") && screen.contains("riferimento"), "{screen}");
        assert!(screen.contains("▼ -16.7%"), "Q8_0 against Q4_K_M's 30 t/s: {screen}");
        h.key(KeyCode::Tab);
        assert!(h.draw().contains("installazione"), "back to the history");
    }

    #[test]
    fn speculative_runs_need_a_server() {
        let p: Preset = [("draft".to_string(), "/m/small.gguf".to_string())].into();
        let c = ctx(); // an install whose llama-server doesn't exist
        let mut h = Harness::new(Box::new(SpecBench::new(Path::new("/m/big.gguf"), &p)), c);
        h.tick();
        let screen = h.draw();
        assert!(screen.contains("small.gguf") && screen.contains("✖"), "{screen}");
        assert!(screen.contains("ripeti"), "{screen}");
        let with = End { tps: 30.0, ..End::default() };
        let without = End { tps: 20.0, ..End::default() };
        assert!(verdict(&with, &without).0.contains("×1.50"));
        assert_eq!(verdict(&without, &with).1, ERR);
        h.key(KeyCode::Esc);
        assert_eq!(h.depth(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn speculative_with_and_without_on_the_fake_server() {
        use crate::{fake, preset};
        let mut c = ctx();
        c.hw.inst = Some(fake::install());
        let m = crate::tui::tests::model("Spec-Big-Q4_K_M.gguf");
        let draft = crate::tui::tests::model("Spec-Small-Q4_K_M.gguf");
        let mut p = preset::defaults(&m);
        p.insert("port".into(), crate::tui::tests::free_port());
        p.insert("draft".into(), ps(&draft));
        let mut h = Harness::new(Box::new(SpecBench::new(&m, &p)), c);
        h.tick_until(|h| h.draw().contains("più o meno uguale")); // the fake answers at 42 t/s both times
        assert!(h.draw().contains("42.0 tok/s"), "{}", h.draw());
        h.key(KeyCode::Esc);
    }
}
