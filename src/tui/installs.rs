//! llama.cpp installations: list (activate / update / delete / import), prebuilt release
//! (tag → variant → download) and source build with live log.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use regex::Regex;

use super::models::{Guard, install_users};
use super::widgets::*;
use super::{Act, Answer, Ctx, Ev, Fetch, Key, Screen, Task, answer};
use crate::common::*;
use crate::installs::{self as inst, Install, Progress, Release, Variant};

/// Make `i` the active install, remembering the one it replaces (`z` goes back to it).
fn activate(ctx: &mut Ctx, i: &Install) {
    let old = ctx.hw.inst.clone();
    if inst::activate(&mut ctx.state, &i.name).is_err() {
        // not registered on disk (yet): the name alone
        ctx.state.install = Some(i.name.clone());
        ctx.save();
    }
    ctx.reload_hw();
    if let Some(o) = old.filter(|o| o.name != i.name) {
        warn_users(ctx, &o);
    }
}

/// Servers keep the install they started from: say so when the active one changes under them.
fn warn_users(ctx: &mut Ctx, old: &Install) {
    let n = install_users(ctx, old).len();
    if n > 0 {
        ctx.toast(
            trf!(
                "⚠ {n} servers still run on {}: they keep it until you restart them",
                "⚠ {n} server girano ancora su {}: la tengono finché non li riavvii",
                old.name
            ),
            WARN,
        );
    }
}

/// Messages of an update: the download, the check, the end.
enum UpMsg {
    File(String),
    Prog(Dl),
    Checking,
    Done(Result<(Install, String), String>),
}

/// The newest release tag, and a newer build of the active install's variant (both None when
/// unknown).
type Latest = (Option<String>, Option<(String, Variant)>);

pub struct Installs {
    list: List,
    insts: Vec<Install>,
    versions: Vec<String>,
    vtask: Task<(usize, String)>,
    latest: Option<String>,
    ltask: Option<Task<Latest>>,
    /// a newer build of the active install's variant (★★★: one key installs it, checks it, switches)
    update: Option<(String, Variant)>,
    /// what `z` goes back to: the install active before this one, while it's still there
    prev: Option<Install>,
    /// the update under way: messages, cancel, progress, checking
    job: Option<(Task<UpMsg>, Arc<AtomicBool>, Transfer, bool)>,
    /// the install of the pending delete / rebuild
    pending: Option<Install>,
    guard: Guard,
    started: bool,
    /// the active install when the check for a newer build started
    checked_for: Option<String>,
}

impl Installs {
    pub fn new() -> Self {
        let insts = inst::all_installs();
        let all = insts.clone();
        let vtask = Task::spawn(move |tx| {
            for (i, x) in all.iter().enumerate() {
                let _ = tx.send((i, inst::version(x)));
            }
        });
        let mut list = List::new(0);
        list.set_len(insts.len());
        Self {
            versions: vec![String::new(); insts.len()],
            insts,
            list,
            vtask,
            latest: None,
            ltask: None,
            update: None,
            prev: None,
            job: None,
            pending: None,
            guard: Guard::default(),
            started: false,
            checked_for: None,
        }
    }

    /// What `z` goes back to, the active install selected, and the check for a newer build.
    fn start(&mut self, ctx: &Ctx) {
        self.started = true;
        self.prev = inst::previous(&ctx.state);
        if let Some(i) = self.active(ctx) {
            self.list.sel = self.insts.iter().position(|x| x.name == i.name).unwrap_or(0);
        }
        self.check(ctx);
    }

    /// Ask GitHub (in the background) for the newest build and, for the active release install, a
    /// newer build of its variant.
    fn check(&mut self, ctx: &Ctx) {
        if !self.insts.iter().any(|i| i.kind == "release") {
            return;
        }
        self.checked_for = self.active(ctx).map(|i| i.name.clone());
        let state = ctx.state.clone();
        self.ltask = Some(Task::once(move || {
            let latest = inst::latest_tag();
            // the install the user made active (with none chosen the first one stands in, and u
            // installs a newer build through the release screen, as for any other row)
            let current = state.install.as_ref().and_then(|_| inst::active(&state));
            // the whole list (GitHub's rate limit) only when a newer build exists at all
            let newer = latest.as_ref().is_some_and(|l| current.is_some_and(|c| inst::newer_release(&c, l)));
            let update = if newer { inst::check_update(&state).ok().flatten() } else { None };
            (latest, update)
        }));
    }

    /// The newest release tag when it is newer than install `i`.
    fn newer(&self, i: &Install) -> Option<&String> {
        self.latest.as_ref().filter(|l| inst::newer_release(i, l))
    }

    fn selected(&self) -> Option<&Install> {
        self.insts.get(self.list.sel)
    }

    fn active(&self, ctx: &Ctx) -> Option<&Install> {
        self.insts.iter().find(|i| Some(&i.name) == ctx.state.install.as_ref()).or(self.insts.first())
    }

    /// The question before the update: what happens, and to the servers running.
    fn ask_update(&mut self, ctx: &mut Ctx) {
        let (Some((tag, v)), Some(cur)) = (self.update.clone(), self.active(ctx).cloned()) else { return };
        let name = inst::release_name(&tag, &v.variant);
        if inst::downloading(&name) {
            return ctx.toast(
                trf!(
                    "{name} is being downloaded right now (here or by another Corral): wait for it",
                    "{name} si sta scaricando proprio ora (qui o da un altro Corral): aspetta che finisca"
                ),
                WARN,
            );
        }
        if inst::exists(&name) {
            let q = trf!(
                "{name} is already installed: make it the active one? ({} stays: z goes back to it)",
                "{name} è già installata: la rendo attiva? ({} resta: z torna lì)",
                cur.name
            );
            return ctx.ask("switch", Modal::ask(&q, true));
        }
        let mut body = vec![
            Line::from(vec![
                sp("1  ", bold(SIDE)),
                sp(
                    trf!(
                        "download {name} ({}) as a new install",
                        "scarico {name} ({}) come nuova installazione",
                        size(v.size)
                    ),
                    st(FG),
                ),
            ]),
            Line::from(vec![
                sp("2  ", bold(SIDE)),
                sp(
                    tr!(
                        "check that it starts (llama-server --version): if not, it goes away",
                        "controllo che parta (llama-server --version): se no, la tolgo"
                    ),
                    st(FG),
                ),
            ]),
            Line::from(vec![
                sp("3  ", bold(SIDE)),
                sp(
                    trf!(
                        "make it the active one; {} stays, and z goes back to it",
                        "la rendo attiva; {} resta, e z torna lì",
                        cur.name
                    ),
                    st(FG),
                ),
            ]),
        ];
        let n = install_users(ctx, &cur).len();
        if n > 0 {
            body.push(Line::default());
            body.push(Line::from(sp(
                trf!(
                    "{n} servers run on {}: they keep running on it until you restart them",
                    "{n} server girano su {}: continuano lì finché non li riavvii",
                    cur.name
                ),
                st(WARN),
            )));
        }
        body.push(Line::default());
        body.push(Line::from(sp(tr!("Update?", "Aggiorno?"), st(FG))));
        let title = trf!("update to {tag}", "aggiorna a {tag}");
        ctx.ask("update", Modal::confirm(&title, body, true));
    }

    fn start_update(&mut self) {
        let Some((tag, v)) = self.update.clone() else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let task = Task::spawn(move |tx| {
            let mut last = String::new();
            let progress = |file: &str, p: Dl| {
                if file != last {
                    last = file.to_string();
                    let _ = tx.send(UpMsg::File(last.clone()));
                }
                let _ = tx.send(UpMsg::Prog(p));
                !stop.load(Ordering::Relaxed)
            };
            let r = inst::install_verified(&tag, &v, &mut { progress }, &mut || drop(tx.send(UpMsg::Checking)));
            let _ = tx.send(UpMsg::Done(r));
        });
        self.job = Some((task, cancel, Transfer::new(""), false));
    }

    /// Make install `name` the active one (after an update, or one already there).
    fn switch_to(&mut self, ctx: &mut Ctx, name: &str, version: Option<String>) {
        let old = self.active(ctx).cloned();
        if let Err(e) = inst::activate(&mut ctx.state, name) {
            return ctx.error(e);
        }
        ctx.reload_hw();
        let v = version.map_or(String::new(), |v| format!(" ({v})"));
        let back = old.as_ref().map_or(String::new(), |o| trf!(" · z goes back to {}", " · z torna a {}", o.name));
        ctx.toast(trf!("✓ now on {name}{v}{back}", "✓ ora su {name}{v}{back}"), OK);
        if let Some(o) = old {
            warn_users(ctx, &o);
        }
        self.resume(ctx);
    }

    fn ask_rollback(&mut self, ctx: &mut Ctx) {
        let Some(p) = self.prev.clone() else {
            return ctx.toast(
                tr!("no earlier install to go back to", "nessuna installazione precedente a cui tornare"),
                WARN,
            );
        };
        let cur = self.active(ctx).map_or(String::new(), |i| i.name.clone());
        let q = trf!(
            "go back to {}? ({cur} stays: enter on it switches again)",
            "torno a {}? ({cur} resta: invio su di essa per ripassarci)",
            p.name
        );
        ctx.ask("rollback", Modal::ask(&q, true));
    }

    fn rollback(&mut self, ctx: &mut Ctx) {
        let cur = self.active(ctx).cloned();
        match inst::rollback(&mut ctx.state) {
            Ok(p) => {
                ctx.reload_hw();
                ctx.toast(trf!("↩ back on {}", "↩ di nuovo su {}", p.name), OK);
                if let Some(c) = cur {
                    warn_users(ctx, &c);
                }
                self.resume(ctx);
            }
            Err(e) => ctx.error(e),
        }
    }

    fn ask_remove(&mut self, ctx: &mut Ctx, i: Install) {
        // an imported folder only leaves the list: its files stay where the servers use them
        if i.kind != "external" && !self.guard.free(ctx, &i.name, install_users(ctx, &i), "remove") {
            self.pending = Some(i);
            return;
        }
        let q = if i.kind == "external" {
            trf!(
                "remove {} from the list? (the original folder isn't touched)",
                "tolgo {} dall'elenco? (la cartella originale non viene toccata)",
                i.name
            )
        } else {
            trf!("delete {} and all its files?", "elimino {} e tutti i suoi file?", inst::install_dir(&i).display())
        };
        ctx.ask("remove", Modal::ask(&q, i.kind == "external"));
        self.pending = Some(i);
    }

    fn ask_rebuild(&mut self, ctx: &mut Ctx, i: Install) {
        if !self.guard.free(ctx, &i.name, install_users(ctx, &i), "rebuild") {
            self.pending = Some(i);
            return;
        }
        let r = i.git_ref.clone().unwrap_or("master".into());
        ctx.ask("ref", Modal::prompt(&trf!("update {}", "aggiorna {}", i.name), "branch / tag / commit", &r));
        self.pending = Some(i);
    }

    fn on_update_key(&mut self, ctx: &mut Ctx) {
        let Some(i) = self.selected().cloned() else { return };
        let is_active = ctx.state.install.as_ref() == Some(&i.name);
        match i.kind.as_str() {
            "source" => self.ask_rebuild(ctx, i),
            "release" if is_active && self.update.is_some() => self.ask_update(ctx),
            "release" => match (self.newer(&i), inst::release_variant(&i)) {
                (Some(l), Some(v)) => {
                    let q = trf!(
                        "install {} next to {} and make it the active one? (the old one stays as a fallback)",
                        "installo {} accanto a {} e la rendo attiva? (la vecchia resta come fallback)",
                        inst::release_name(l, &v),
                        i.name
                    );
                    ctx.ask("upgrade", Modal::ask(&q, true));
                }
                (Some(_), None) => ctx.toast(
                    tr!(
                        "unknown variant: install the new release with r",
                        "variante sconosciuta: installa la nuova release con r"
                    ),
                    WARN,
                ),
                (None, _) if self.ltask.is_some() => {
                    ctx.toast(tr!("checking the latest release…", "controllo l'ultima release…"), WARN)
                }
                (None, _) => match &self.latest {
                    Some(l) => {
                        ctx.toast(trf!("already on the latest release ({l})", "già all'ultima release ({l})"), OK)
                    }
                    None => ctx.toast(
                        tr!(
                            "latest release unknown (GitHub unreachable?): use r",
                            "ultima release sconosciuta (GitHub non raggiungibile?): usa r"
                        ),
                        WARN,
                    ),
                },
            },
            _ => ctx.toast(
                tr!(
                    "imported folders are updated by hand: I don't touch them",
                    "le cartelle importate si aggiornano a mano, non le tocco"
                ),
                WARN,
            ),
        }
    }

    fn answer(&mut self, tag: &str, a: &Answer, ctx: &mut Ctx) -> Act {
        match (tag, a) {
            ("import", Answer::Text(t)) if !t.is_empty() => match inst::import_dir(&expand(t)) {
                Ok(i) => {
                    ctx.toast(trf!("✓ imported {} ({})", "✓ importata {} ({})", i.name, i.backend), OK);
                    activate(ctx, &i);
                    self.resume(ctx);
                }
                Err(e) => ctx.error(e),
            },
            ("remove", Answer::Yes) => {
                if let Some(i) = self.pending.take() {
                    match inst::remove(&i) {
                        Ok(()) => {
                            ctx.toast(trf!("deleted {}", "eliminata {}", i.name), OK);
                            // only once it's gone: a delete that failed half-way leaves it the active one
                            if ctx.state.install.as_ref() == Some(&i.name) {
                                ctx.state.install = None;
                                ctx.save();
                            }
                        }
                        Err(e) => ctx.error(e),
                    }
                    ctx.reload_hw();
                    self.resume(ctx);
                }
            }
            ("update", Answer::Yes) => self.start_update(),
            ("switch", Answer::Yes) => {
                if let Some((tag, v)) = self.update.clone() {
                    self.switch_to(ctx, &inst::release_name(&tag, &v.variant), None);
                }
            }
            ("rollback", Answer::Yes) => self.rollback(ctx),
            ("stop", Answer::Yes) => {
                if let Some((_, c, _, _)) = &self.job {
                    c.store(true, Ordering::Relaxed);
                }
            }
            ("upgrade", Answer::Yes) => {
                if let Some(i) = self.selected()
                    && let (Some(tag), Some(v)) = (self.latest.clone(), inst::release_variant(i))
                {
                    return Act::Push(Box::new(ReleaseScreen::upgrade(tag, v)));
                }
            }
            ("ref", Answer::Text(r)) if !r.is_empty() => {
                if let Some(mut i) = self.pending.take() {
                    i.git_ref = Some(r.clone());
                    return Act::Push(Box::new(Build::update(i)));
                }
            }
            _ => {}
        }
        Act::None
    }

    /// The notes above the list: a newer build of the active install, what `z` goes back to.
    fn notes(&self, ctx: &Ctx) -> Vec<Line<'static>> {
        let mut out = vec![];
        let active = self.active(ctx);
        if let (Some((tag, v)), Some(a)) = (&self.update, active) {
            out.push(Line::from(sp(
                trf!(
                    "↑ {tag} is out for {}: u on {} installs it next to it, checks it and switches (z goes back)",
                    "↑ è uscita la {tag} per {}: u su {} la installa accanto, la prova e ci passa (z torna indietro)",
                    v.variant,
                    a.name
                ),
                bold(WARN),
            )));
        } else {
            let have_latest = self.insts.iter().any(|i| i.git_ref.is_some() && i.git_ref == self.latest);
            let outdated = self.insts.iter().any(|i| self.newer(i).is_some());
            if let Some(l) = self.latest.as_ref().filter(|_| outdated && !have_latest) {
                out.push(Line::from(sp(
                    trf!(
                        "↑ new release {l} available: select a release and press u (the old one stays)",
                        "↑ nuova release {l} disponibile: seleziona una release e premi u (la vecchia resta)"
                    ),
                    st(WARN),
                )));
            }
        }
        if let Some(p) = &self.prev {
            out.push(Line::from(sp(
                trf!(
                    "↩ before it: {} · z goes back to it (until you delete it)",
                    "↩ prima c'era: {} · z ci torna (finché non la elimini)",
                    p.name
                ),
                st(DIM),
            )));
        }
        out
    }
}

impl Screen for Installs {
    fn title(&self) -> String {
        tr!("installs", "installazioni").into()
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        if self.job.is_some() {
            return vec![(KeyCode::Esc, "esc", tr!("stop the update", "interrompi l'aggiornamento"))];
        }
        let mut k = vec![
            (KeyCode::Enter, tr!("enter", "invio"), tr!("activate", "attiva")),
            (KeyCode::Char('r'), "r", "release"),
            (KeyCode::Char('b'), "b", "build"),
            (KeyCode::Char('i'), "i", tr!("import", "importa")),
            (KeyCode::Char('u'), "u", tr!("update", "aggiorna")),
        ];
        if self.prev.is_some() {
            k.push((KeyCode::Char('z'), "z", tr!("go back", "torna indietro")));
        }
        k.extend([(KeyCode::Char('x'), "x", tr!("delete", "elimina")), (KeyCode::Esc, "esc", tr!("back", "indietro"))]);
        k
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        if self.insts.is_empty() {
            let t = vec![
                Line::from(sp(tr!("no llama.cpp install", "nessuna installazione di llama.cpp"), st(WARN))),
                Line::default(),
                Line::from(sp(
                    tr!(
                        "r  download a prebuilt release (recommended)",
                        "r  scarica una release precompilata (consigliato)"
                    ),
                    st(FG),
                )),
                Line::from(sp(
                    tr!(
                        "b  build from source (Vulkan, CUDA, Metal, CPU, custom flags)",
                        "b  compila da sorgente (Vulkan, CUDA, Metal, CPU, flag custom)"
                    ),
                    st(FG),
                )),
                Line::from(sp(
                    tr!(
                        "i  import a llama.cpp folder you already have",
                        "i  importa una cartella llama.cpp che hai già"
                    ),
                    st(FG),
                )),
            ];
            f.render_widget(Paragraph::new(t), area);
            return;
        }
        let notes = self.notes(ctx);
        let job_h = if self.job.is_some() { 7 } else { 0 };
        let notes_h = if notes.is_empty() { 0 } else { notes.len() as u16 + 1 };
        let [note, table, job] =
            Layout::vertical([Constraint::Length(notes_h), Constraint::Fill(1), Constraint::Length(job_h)]).areas(area);
        f.render_widget(Paragraph::new(notes), note);
        let active = self.active(ctx).map(|i| i.name.clone());
        self.list.mark = self.insts.iter().position(|i| Some(&i.name) == active.as_ref());
        let rows = self
            .insts
            .iter()
            .zip(&self.versions)
            .map(|(i, v)| {
                let v = match self.newer(i) {
                    _ if v.is_empty() => sp(format!("{}", spinner()), st(DIM)),
                    Some(l) => sp(format!("{v} ↑ {l}"), st(WARN)),
                    None => cell(v.clone()),
                };
                let name = if self.prev.as_ref().is_some_and(|p| p.name == i.name) {
                    sp(format!("{} ↩", i.name), bold(FG))
                } else {
                    sp(i.name.clone(), bold(FG))
                };
                vec![name, cell(i.kind.clone()), cell(i.backend.clone()), v, sp(short(&i.bin_dir), st(DIM))]
            })
            .collect();
        let head = [
            tr!("name", "nome"),
            tr!("kind", "tipo"),
            "backend",
            tr!("version", "versione"),
            tr!("binaries", "binari"),
        ];
        self.list.draw(f, table, &head, rows, ctx);
        if let Some((_, _, t, checking)) = &self.job {
            let blk = panel(tr!("update", "aggiornamento"), LOAD);
            let inner = blk.inner(job);
            f.render_widget(blk, job);
            let mut lines = t.lines(inner.width as usize);
            if *checking {
                lines = vec![Line::from(sp(
                    format!("{} {}", spinner(), tr!("checking that it starts…", "controllo che parta…")),
                    st(LOAD),
                ))];
            }
            f.render_widget(Paragraph::new(lines), inner);
        }
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if self.guard.on(ev, ctx) {
            return Act::None;
        }
        if let Ev::Answer(tag, a) = ev {
            return self.answer(tag, a, ctx);
        }
        if self.job.is_some() {
            // nothing else while a build is downloaded and switched to
            if matches!(key(ev), Some(KeyCode::Esc | KeyCode::Char('q'))) {
                ctx.ask("stop", Modal::ask(tr!("stop the update?", "interrompo l'aggiornamento?"), false));
                return Act::None;
            }
            return if matches!(ev, Ev::Key(_)) { Act::Pass } else { Act::None };
        }
        if let Some(Hit::Open(i)) = self.list.on(ev) {
            let i = self.insts[i].clone();
            ctx.toast(trf!("active: {}", "attiva: {}", i.name), OK);
            activate(ctx, &i);
            self.prev = inst::previous(&ctx.state);
            return Act::None;
        }
        match key(ev) {
            Some(KeyCode::Char('r')) => Act::Push(Box::new(ReleaseScreen::new())),
            Some(KeyCode::Char('b')) => Act::Push(Box::new(Build::new())),
            Some(KeyCode::Char('i')) => {
                let cand = ps(&inst::external_candidate());
                ctx.ask(
                    "import",
                    Modal::prompt(
                        tr!("import a llama.cpp folder", "importa cartella llama.cpp"),
                        tr!(
                            "a checkout with build/bin, or an extracted release",
                            "checkout con build/bin o release estratta"
                        ),
                        &cand,
                    ),
                );
                Act::None
            }
            Some(KeyCode::Char('u')) => {
                self.on_update_key(ctx);
                Act::None
            }
            Some(KeyCode::Char('z')) => {
                self.ask_rollback(ctx);
                Act::None
            }
            Some(KeyCode::Char('x')) => {
                if let Some(i) = self.selected().cloned() {
                    self.ask_remove(ctx, i);
                }
                Act::None
            }
            _ => Act::Pass,
        }
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if !self.started {
            self.start(ctx);
        }
        if let Some((l, u)) = answer(&mut self.ltask) {
            (self.latest, self.update) = (l, u);
        }
        for (i, v) in self.vtask.poll() {
            if let Some(slot) = self.versions.get_mut(i) {
                *slot = v;
            }
        }
        match (self.guard.ready(ctx), self.pending.clone()) {
            (Some("remove"), Some(i)) => self.ask_remove(ctx, i),
            (Some("rebuild"), Some(i)) => self.ask_rebuild(ctx, i),
            _ => {}
        }
        let Some((task, cancel, bar, checking)) = self.job.as_mut() else { return Act::None };
        let cancelled = cancel.load(Ordering::Relaxed);
        let mut done = None;
        for m in task.poll() {
            match m {
                UpMsg::File(f) => *bar = Transfer::new(&f),
                UpMsg::Prog(p) => bar.update(p),
                UpMsg::Checking => *checking = true,
                UpMsg::Done(r) => done = Some(r),
            }
        }
        match done {
            Some(Ok((i, version))) => {
                self.job = None;
                super::notify(&trf!("updated to {}", "aggiornato a {}", i.name));
                self.switch_to(ctx, &i.name, Some(version));
            }
            Some(Err(_)) if cancelled => {
                self.job = None;
                ctx.toast(
                    tr!("update stopped: nothing changed", "aggiornamento interrotto: non è cambiato nulla"),
                    WARN,
                );
            }
            Some(Err(e)) => {
                self.job = None;
                super::notify(tr!("llama.cpp update failed", "aggiornamento di llama.cpp non riuscito"));
                ctx.error(trf!("update failed: {e}", "aggiornamento non riuscito: {e}"));
            }
            None => {}
        }
        Act::None
    }

    fn resume(&mut self, ctx: &mut Ctx) {
        let sel = self.list.sel;
        let old = std::mem::replace(self, Self::new());
        self.started = true;
        self.prev = inst::previous(&ctx.state);
        self.list.sel = sel.min(self.insts.len().saturating_sub(1));
        // what GitHub said still holds while the active install is the same
        if old.checked_for.is_some() && old.checked_for.as_ref() == self.active(ctx).map(|i| &i.name) {
            (self.latest, self.update, self.ltask, self.checked_for) =
                (old.latest, old.update, old.ltask, old.checked_for);
        } else {
            self.latest = old.latest;
            self.check(ctx);
        }
    }
}

// -- release -----------------------------------------------------------------------------------

type Loaded = Result<(Vec<Release>, Option<(u32, u32)>), String>;

pub struct ReleaseScreen {
    load: Option<Task<Loaded>>,
    releases: Vec<Release>,
    drv: Option<(u32, u32)>,
    variants: Vec<Variant>, // non-empty = choosing the variant of releases[tag]
    tag: usize,
    list: List,
    job: Option<(Task<Fetch<Install>>, Arc<AtomicBool>, Transfer)>,
    upgrade: Option<(String, String)>, // (tag, variant) to install right after loading
    guard: Guard,
}

impl ReleaseScreen {
    pub fn new() -> Self {
        Self {
            load: Some(Task::once(|| inst::releases().map(|r| (r, inst::driver_cuda())))),
            releases: vec![],
            drv: None,
            variants: vec![],
            tag: 0,
            list: List::new(0),
            job: None,
            upgrade: None,
            guard: Guard::default(),
        }
    }

    /// Install `variant` of release `tag` straight away (update of a release install).
    pub fn upgrade(tag: String, variant: String) -> Self {
        let mut s = Self::new();
        s.upgrade = Some((tag, variant));
        s
    }

    fn auto_start(&mut self, ctx: &mut Ctx) {
        let Some((tag, variant)) = self.upgrade.take() else { return };
        let Some(t) = self.releases.iter().position(|r| r.tag_name == tag) else {
            return ctx
                .error(trf!("release {tag} not found among the latest", "release {tag} non trovata tra le ultime"));
        };
        self.pick_tag(t, ctx);
        match self.variants.iter().position(|v| v.variant == variant) {
            Some(i) => {
                self.list.sel = i;
                self.install(ctx);
            }
            None => ctx.toast(
                trf!("{tag} has no {variant} variant: pick one", "{tag} non ha la variante {variant}: scegline una"),
                WARN,
            ),
        }
    }

    fn pick_tag(&mut self, i: usize, ctx: &mut Ctx) {
        let Some((os, arch)) = inst::platform() else {
            let msg = trf!(
                "no prebuilt release for {}-{}: use the source build",
                "nessuna release precompilata per {}-{}: usa la build da sorgente",
                std::env::consts::OS,
                std::env::consts::ARCH
            );
            return ctx.error(msg);
        };
        let v = inst::release_variants(&self.releases[i], self.drv, os, arch);
        if v.is_empty() {
            return ctx.error(trf!(
                "no {os}-{arch} binaries in this release",
                "nessun binario {os}-{arch} in questa release"
            ));
        }
        let rec = inst::recommended(&v);
        self.tag = i;
        self.variants = v;
        self.list = List::new(rec);
        self.list.mark = Some(rec);
    }

    /// Install the selected variant; one already there is asked about first, and refused while it
    /// is being downloaded or a server runs on it.
    fn install(&mut self, ctx: &mut Ctx) {
        let name = inst::release_name(&self.releases[self.tag].tag_name, &self.variants[self.list.sel].variant);
        if inst::downloading(&name) {
            return ctx.toast(
                trf!(
                    "{name} is being downloaded right now (here or by another Corral): wait for it",
                    "{name} si sta scaricando proprio ora (qui o da un altro Corral): aspetta che finisca"
                ),
                WARN,
            );
        }
        let Some(old) = inst::all_installs().into_iter().find(|i| i.name == name) else { return self.start() };
        if self.guard.free(ctx, &name, install_users(ctx, &old), "reinstall") {
            ctx.ask(
                "reinstall",
                Modal::ask(&trf!("{name} already exists, install it again?", "{name} esiste già, reinstallo?"), false),
            );
        }
    }

    fn start(&mut self) {
        let tag = self.releases[self.tag].tag_name.clone();
        let v = self.variants[self.list.sel].clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let task = Task::spawn(move |tx| {
            let mut last = String::new();
            let r = inst::install_release(&tag, &v, &mut |file, p| {
                if file != last {
                    last = file.to_string();
                    let _ = tx.send(Fetch::File(last.clone()));
                }
                let _ = tx.send(Fetch::Prog(p));
                !stop.load(Ordering::Relaxed)
            });
            let _ = tx.send(Fetch::Done(r));
        });
        self.job = Some((task, cancel, Transfer::new("")));
    }
}

impl Drop for ReleaseScreen {
    fn drop(&mut self) {
        if let Some((_, c, _)) = &self.job {
            c.store(true, Ordering::Relaxed);
        }
    }
}

impl Screen for ReleaseScreen {
    fn title(&self) -> String {
        match self.releases.get(self.tag) {
            Some(r) if !self.variants.is_empty() => format!("release {}", r.tag_name),
            _ => tr!("prebuilt release", "release precompilata").into(),
        }
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        if self.job.is_some() {
            return vec![(KeyCode::Esc, "esc", tr!("stop", "interrompi"))];
        }
        let what = if self.variants.is_empty() {
            tr!("pick a tag", "scegli tag")
        } else {
            tr!("install the variant", "installa variante")
        };
        vec![(KeyCode::Enter, tr!("enter", "invio"), what), (KeyCode::Esc, "esc", tr!("back", "indietro"))]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        if self.load.is_some() {
            let msg = format!("{} {}", spinner(), tr!("asking GitHub…", "interrogo GitHub…"));
            f.render_widget(Paragraph::new(sp(msg, st(LOAD))), area);
            return;
        }
        let job_h = if self.job.is_some() { 7 } else { 0 };
        let [info, table, job] =
            Layout::vertical([Constraint::Length(2), Constraint::Fill(1), Constraint::Length(job_h)]).areas(area);
        if self.variants.is_empty() {
            f.render_widget(
                Paragraph::new(sp(
                    tr!(
                        "latest releases of ggml-org/llama.cpp (● = newest)",
                        "ultime release di ggml-org/llama.cpp (● = più recente)"
                    ),
                    st(DIM),
                )),
                info,
            );
            let rows = self
                .releases
                .iter()
                .map(|r| {
                    vec![sp(r.tag_name.clone(), bold(FG)), cell(r.published_at.get(..10).unwrap_or("").to_string())]
                })
                .collect();
            self.list.mark = Some(0);
            self.list.draw(f, table, &["tag", tr!("date", "data")], rows, ctx);
        } else {
            let drv = if cfg!(target_os = "macos") {
                String::new()
            } else {
                self.drv.map_or(tr!("no NVIDIA driver found", "nessun driver NVIDIA rilevato").into(), |(a, b)| {
                    format!("driver NVIDIA: CUDA {a}.{b}")
                })
            };
            f.render_widget(
                Paragraph::new(sp(trf!("{drv}  (● = recommended)", "{drv}  (● = consigliata)"), st(DIM))),
                info,
            );
            let rows = self
                .variants
                .iter()
                .map(|v| {
                    vec![
                        sp(v.variant.clone(), bold(FG)),
                        cell(format!("{:.0} MiB", v.size as f64 / 1048576.0)),
                        sp(v.status.clone(), st(if v.ok { OK } else { WARN })),
                    ]
                })
                .collect();
            let head = [tr!("variant", "variante"), tr!("size", "dimensione"), tr!("compatibility", "compatibilità")];
            self.list.draw(f, table, &head, rows, ctx);
        }
        if let Some((_, _, t)) = &self.job {
            let blk = panel(tr!("install", "installazione"), LOAD);
            let inner = blk.inner(job);
            f.render_widget(blk, job);
            f.render_widget(Paragraph::new(t.lines(inner.width as usize)), inner);
        }
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if self.guard.on(ev, ctx) {
            return Act::None;
        }
        match ev {
            Ev::Answer("reinstall", Answer::Yes) => {
                self.start();
                return Act::None;
            }
            Ev::Answer("stop", Answer::Yes) => {
                if let Some((_, c, _)) = &self.job {
                    c.store(true, Ordering::Relaxed);
                }
                return Act::None;
            }
            Ev::Answer(..) => return Act::None,
            _ => {}
        }
        if self.job.is_some() {
            if matches!(key(ev), Some(KeyCode::Esc | KeyCode::Char('q'))) {
                ctx.ask("stop", Modal::ask(tr!("stop the install?", "interrompo l'installazione?"), false));
                return Act::None;
            }
            return if matches!(ev, Ev::Key(_)) { Act::Pass } else { Act::None };
        }
        if let Some(Hit::Open(i)) = self.list.on(ev) {
            if self.variants.is_empty() {
                self.pick_tag(i, ctx);
            } else {
                self.install(ctx);
            }
            return Act::None;
        }
        if !self.variants.is_empty() && matches!(key(ev), Some(KeyCode::Esc | KeyCode::Char('q'))) {
            self.variants.clear(); // back to the tags
            self.list = List::new(self.tag);
            return Act::None;
        }
        Act::Pass
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if self.guard.ready(ctx).is_some() && !self.variants.is_empty() && self.job.is_none() {
            self.install(ctx);
        }
        if let Some(t) = self.load.as_mut()
            && let Some(r) = t.poll().pop()
        {
            self.load = None;
            match r {
                Ok((rel, _)) if rel.is_empty() => {
                    ctx.error(tr!("no releases found", "nessuna release trovata"));
                    return Act::Pop;
                }
                Ok((rel, drv)) => {
                    (self.releases, self.drv) = (rel, drv);
                    self.auto_start(ctx);
                }
                Err(e) => {
                    ctx.error(trf!("can't reach GitHub: {e}", "impossibile contattare GitHub: {e}"));
                    return Act::Pop;
                }
            }
        }
        let Some((task, cancel, bar)) = self.job.as_mut() else { return Act::None };
        let cancelled = cancel.load(Ordering::Relaxed);
        for m in task.poll() {
            match m {
                Fetch::File(f) => *bar = Transfer::new(&f),
                Fetch::Prog(p) => bar.update(p),
                Fetch::Done(Ok(i)) => {
                    ctx.toast(
                        trf!(
                            "✓ installed {} · it's the active one now",
                            "✓ installata {} · ora è quella attiva",
                            i.name
                        ),
                        OK,
                    );
                    super::notify(&trf!("installed {}", "installata {}", i.name));
                    activate(ctx, &i);
                    self.job = None;
                    return Act::Pop;
                }
                Fetch::Done(Err(_)) if cancelled => {
                    ctx.toast(tr!("install stopped", "installazione interrotta"), WARN);
                    self.job = None;
                    return Act::None;
                }
                Fetch::Done(Err(e)) => {
                    super::notify(tr!("llama.cpp install failed", "installazione di llama.cpp non riuscita"));
                    ctx.error(trf!("install failed: {e}", "installazione fallita: {e}"));
                    self.job = None;
                    return Act::None;
                }
            }
        }
        Act::None
    }
}

// -- source build ------------------------------------------------------------------------------

static RE_PCT: LazyLock<Regex> = re!(r"^\[\s*(\d+)%\]");

enum Phase {
    Pick,
    Running,
    Failed(String),
}

pub struct Build {
    phase: Phase,
    opts: Vec<(&'static str, &'static str, &'static [&'static str])>,
    checks: Vec<(bool, String)>,
    list: List,
    // answers collected by the prompts
    backend: usize,
    git_ref: String,
    extra: String,
    // running
    inst: Option<Install>,
    is_update: bool,
    task: Option<Task<Result<Install, String>>>,
    lines: Option<Task<Progress>>,
    cancel: Arc<AtomicBool>,
    step: &'static str,
    pct: usize,
    log: VecDeque<Line<'static>>,
    t0: Instant,
    guard: Guard,
}

impl Build {
    pub fn new() -> Self {
        let opts = inst::build_options();
        let checks = opts.iter().map(|(b, _, _)| inst::prereqs(b)).collect();
        Self {
            phase: Phase::Pick,
            opts,
            checks,
            list: List::new(0),
            backend: 0,
            git_ref: "master".into(),
            extra: String::new(),
            inst: None,
            is_update: false,
            task: None,
            lines: None,
            cancel: Arc::new(AtomicBool::new(false)),
            step: "",
            pct: 0,
            log: VecDeque::new(),
            t0: Instant::now(),
            guard: Guard::default(),
        }
    }

    /// Rebuild an existing source install at its (new) git_ref.
    pub fn update(i: Install) -> Self {
        let mut b = Self::new();
        b.is_update = true;
        b.run(i);
        b
    }

    fn run(&mut self, mut i: Install) {
        let cancel = self.cancel.clone();
        let (ltx, lrx) = std::sync::mpsc::channel();
        self.lines = Some(Task::from_rx(lrx));
        self.task = Some(Task::once(move || inst::build(&mut i, &cancel, &mut |p| drop(ltx.send(p))).map(|()| i)));
        (self.phase, self.t0, self.pct, self.step) = (Phase::Running, Instant::now(), 0, "");
        self.log.clear();
    }

    fn create(&mut self, ctx: &mut Ctx, name: &str) {
        let (backend, _, flags) = self.opts[self.backend];
        let flags =
            flags.iter().map(|f| f.to_string()).chain(self.extra.split_whitespace().map(String::from)).collect();
        match inst::new_source(name, backend, &self.git_ref, flags) {
            Ok(i) => {
                self.inst = Some(i.clone());
                self.run(i);
            }
            Err(e) => ctx.error(e),
        }
    }

    fn answer(&mut self, tag: &str, a: &Answer, ctx: &mut Ctx) {
        let backend = self.opts[self.backend].0;
        match (tag, a) {
            ("prereq", Answer::Yes) => ctx.ask("ref", Modal::prompt("branch / tag / commit", "", &self.git_ref)),
            ("ref", Answer::Text(r)) => {
                self.git_ref = if r.is_empty() { "master".into() } else { r.clone() };
                ctx.ask(
                    "extra",
                    Modal::prompt(
                        tr!("extra cmake flags", "flag cmake extra"),
                        tr!(
                            "e.g. -DGGML_CUDA_FA_ALL_QUANTS=ON (empty = none)",
                            "es. -DGGML_CUDA_FA_ALL_QUANTS=ON (vuoto = nessuno)"
                        ),
                        "",
                    ),
                );
            }
            ("extra", Answer::Text(x)) => {
                if backend == "custom" && x.is_empty() {
                    return ctx.error(tr!("'custom' needs some flags", "per 'custom' servono dei flag"));
                }
                self.extra = x.clone();
                let def = format!("src-{backend}-{}", self.git_ref);
                ctx.ask("name", Modal::prompt(tr!("install name", "nome installazione"), "", &inst::sanitize(&def)));
            }
            ("name", Answer::Text(n)) if !n.is_empty() => {
                let n = inst::sanitize(n);
                self.inst = Some(Install { name: n.clone(), ..placeholder() });
                self.ask_overwrite(ctx);
            }
            ("overwrite", Answer::Yes) => {
                let n = self.inst.as_ref().map(|i| i.name.clone()).unwrap_or_default();
                self.create(ctx, &n);
            }
            ("stop", Answer::Yes) => self.cancel.store(true, Ordering::Relaxed),
            _ => {}
        }
    }

    /// A name already taken is asked about first, and refused while a server runs on that install.
    fn ask_overwrite(&mut self, ctx: &mut Ctx) {
        let n = self.inst.as_ref().map(|i| i.name.clone()).unwrap_or_default();
        match inst::all_installs().into_iter().find(|i| i.name == n) {
            Some(old) if !self.guard.free(ctx, &n, install_users(ctx, &old), "overwrite") => {}
            _ if inst::exists(&n) => {
                ctx.ask(
                    "overwrite",
                    Modal::ask(
                        &trf!(
                            "{n} already exists, delete it and build again?",
                            "{n} esiste già, la cancello e ricompilo?"
                        ),
                        false,
                    ),
                );
            }
            _ => self.create(ctx, &n),
        }
    }
}

fn placeholder() -> Install {
    Install {
        name: String::new(),
        kind: "source".into(),
        backend: String::new(),
        bin_dir: String::new(),
        git_ref: None,
        flags: vec![],
        src_dir: None,
    }
}

impl Drop for Build {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed); // kills cmake if we quit mid-build
    }
}

impl Screen for Build {
    fn title(&self) -> String {
        match &self.inst {
            Some(i) if !matches!(self.phase, Phase::Pick) => format!("build · {}", i.name),
            _ => tr!("source build", "build da sorgente").into(),
        }
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        match self.phase {
            Phase::Pick => vec![
                (KeyCode::Enter, tr!("enter", "invio"), tr!("pick the backend", "scegli backend")),
                (KeyCode::Esc, "esc", tr!("cancel", "annulla")),
            ],
            Phase::Running => vec![(KeyCode::Esc, "esc", tr!("stop the build", "interrompi build"))],
            Phase::Failed(_) => vec![(KeyCode::Esc, "esc", tr!("back", "indietro"))],
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        if let Phase::Pick = self.phase {
            let rows = self
                .opts
                .iter()
                .zip(&self.checks)
                .map(|((b, d, _), (ok, msg))| {
                    vec![sp(*b, bold(FG)), cell(*d), sp(msg.clone(), st(if *ok { OK } else { WARN }))]
                })
                .collect();
            let head = ["backend", tr!("description", "descrizione"), tr!("prerequisites", "prerequisiti")];
            self.list.draw(f, area, &head, rows, ctx);
            return;
        }
        let name = self.inst.as_ref().map_or(String::new(), |i| i.name.clone());
        let (title, color) = match &self.phase {
            Phase::Failed(_) => (trf!("build {name} · failed", "build {name} · fallita"), ERR),
            _ => (format!("build {name}"), LOAD),
        };
        let blk = panel(&title, color);
        let inner = blk.inner(area);
        f.render_widget(blk, area);
        let [head, logs] = Layout::vertical([Constraint::Length(3), Constraint::Fill(1)]).areas(inner);
        let mut b = bar(self.pct as f64 / 100.0, 40, color).to_vec();
        b.push(sp(format!(" {}%  ·  {:.0}s", self.pct, self.t0.elapsed().as_secs_f64()), st(FG)));
        let status = match &self.phase {
            Phase::Failed(e) => sp(format!("✖ {e}"), bold(ERR)),
            _ => sp(format!("{} {}", spinner(), self.step), bold(WARN)),
        };
        f.render_widget(Paragraph::new(vec![Line::from(status), Line::from(b)]), head);
        let n = logs.height as usize;
        let tail: Vec<Line> = self.log.iter().skip(self.log.len().saturating_sub(n)).cloned().collect();
        f.render_widget(Paragraph::new(tail), logs);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if self.guard.on(ev, ctx) {
            return Act::None;
        }
        if let Ev::Answer(tag, a) = ev {
            self.answer(tag, a, ctx);
            return Act::None;
        }
        match self.phase {
            Phase::Running => {
                if matches!(key(ev), Some(KeyCode::Esc | KeyCode::Char('q'))) {
                    ctx.ask("stop", Modal::ask(tr!("stop the build?", "interrompo la build?"), false));
                    return Act::None;
                }
                if matches!(ev, Ev::Key(_)) { Act::Pass } else { Act::None }
            }
            Phase::Failed(_) => Act::Pass,
            Phase::Pick => {
                if let Some(Hit::Open(i)) = self.list.on(ev) {
                    self.backend = i;
                    if self.checks[i].0 {
                        self.answer("prereq", &Answer::Yes, ctx);
                    } else {
                        ctx.ask(
                            "prereq",
                            Modal::ask(&trf!("{}: go on anyway?", "{}: continuo lo stesso?", self.checks[i].1), false),
                        );
                    }
                    return Act::None;
                }
                Act::Pass
            }
        }
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if self.guard.ready(ctx).is_some() {
            self.ask_overwrite(ctx);
        }
        if let Some(l) = self.lines.as_mut() {
            for p in l.poll() {
                match p {
                    Progress::Step(s) => self.step = s,
                    Progress::Line(raw) => {
                        if let Some(m) = RE_PCT.captures(&raw) {
                            self.pct = m[1].parse::<usize>().unwrap_or(self.pct).min(100);
                        }
                        if raw.is_empty() {
                            continue;
                        }
                        let style = st(if raw.to_lowercase().contains("error") { ERR } else { FG });
                        self.log.push_back(Line::from(sp(raw, style)));
                        if self.log.len() > 500 {
                            self.log.pop_front();
                        }
                    }
                }
            }
        }
        let Some(t) = self.task.as_mut() else { return Act::None };
        let Some(r) = t.poll().pop() else { return Act::None };
        self.task = None;
        match r {
            Ok(i) => {
                super::notify(&trf!("build finished: {}", "build finita: {}", i.name));
                if self.is_update {
                    ctx.toast(trf!("✓ updated {}", "✓ aggiornata {}", i.name), OK);
                    ctx.reload_hw();
                } else {
                    ctx.toast(
                        trf!("✓ built {} · it's the active one now", "✓ compilata {} · ora è quella attiva", i.name),
                        OK,
                    );
                    activate(ctx, &i);
                }
                Act::Pop
            }
            Err(e) => {
                if !self.cancel.load(Ordering::Relaxed) {
                    super::notify(tr!("llama.cpp build failed", "build di llama.cpp non riuscita"));
                }
                if !self.is_update
                    && let Some(i) = &self.inst
                {
                    inst::discard(&i.name);
                }
                self.phase = Phase::Failed(e);
                Act::None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use ratatui::crossterm::event::KeyCode;

    use super::*;
    use crate::dashboard::Info;
    use crate::tui::models::kit::{Kit, sleeper_on};
    use crate::tui::tests::ctx;

    /// An install registered under installs/ (its binaries don't exist).
    fn registered(name: &str, kind: &str, git_ref: Option<&str>) -> Install {
        let dir = crate::common::BASE.join("installs").join(name);
        let i = Install {
            name: name.into(),
            kind: kind.into(),
            backend: "cpu".into(),
            bin_dir: ps(&dir.join("bin")),
            git_ref: git_ref.map(String::from),
            flags: vec![],
            src_dir: None,
        };
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("install.json"), serde_json::to_string(&i).unwrap()).unwrap();
        i
    }

    fn installs(active: &str) -> Kit {
        let _ = fs::remove_file(crate::installs::history_path()); // this thread's, from an earlier run
        let mut c = ctx();
        c.state.install = Some(active.into());
        let mut k = Kit::new(Box::new(Installs::new()), c);
        k.tick();
        k
    }

    #[test]
    fn switching_keeps_the_previous_install_to_go_back_to() {
        let old = registered("w8-rb-old", "external", None);
        let new = registered("w8-rb-new", "external", None);
        let mut k = installs(&old.name);
        k.select("w8-rb-new").key(KeyCode::Enter);
        assert_eq!(k.app.ctx.state.install.as_deref(), Some("w8-rb-new"), "{:?}", k.toasts());
        let s = k.draw();
        assert!(
            s.contains("prima c'era: w8-rb-old") && s.contains("w8-rb-old ↩") && s.contains("torna indietro"),
            "{s}"
        );
        k.key(KeyCode::Char('z'));
        assert!(k.draw().contains("torno a w8-rb-old?"), "{}", k.draw());
        k.key(KeyCode::Char('s'));
        assert!(k.toasted("di nuovo su w8-rb-old"), "{:?}", k.toasts());
        assert_eq!(k.ctx().state.install.as_deref(), Some("w8-rb-old"));
        assert!(!k.draw().contains("prima c'era"), "nothing further back");
        let _ = inst::remove(&old);
        let _ = inst::remove(&new);
    }

    #[test]
    fn delete_refused_while_a_server_runs_on_it() {
        // before its sleeper starts: a test that adopts every server in run/ would stop it
        let _servers = crate::fake::shared_servers();
        let i = registered("w8-busy-install", "release", None);
        let mut c = ctx();
        c.servers.push(sleeper_on(
            Info { alias: "w8-on-it".into(), install: i.name.clone(), ..Info::default() },
            Path::new(&i.bin_dir),
        ));
        let mut k = Kit::new(Box::new(Installs::new()), c);
        k.tick();
        k.select("w8-busy-install").key(KeyCode::Char('x'));
        let s = k.draw();
        assert!(s.contains("w8-busy-install è in uso") && s.contains("w8-on-it"), "{s}");
        k.key(KeyCode::Char('s'));
        k.tick_until(|k| k.modal_open() && k.draw().contains("e tutti i suoi file?"));
        k.key(KeyCode::Char('s'));
        assert!(k.toasted("eliminata w8-busy-install"), "{:?}", k.toasts());
        assert!(!inst::exists(&i.name));
    }

    #[test]
    fn an_imported_folder_leaves_the_list_even_in_use() {
        // before its sleeper starts: a test that adopts every server in run/ would stop it
        let _servers = crate::fake::shared_servers();
        let i = registered("w8-ext-in-use", "external", None);
        let mut c = ctx();
        c.servers.push(sleeper_on(
            Info { alias: "w8-ext".into(), install: i.name.clone(), ..Info::default() },
            Path::new(&i.bin_dir),
        ));
        let mut k = Kit::new(Box::new(Installs::new()), c);
        k.tick();
        k.select("w8-ext-in-use").key(KeyCode::Char('x'));
        assert!(k.draw().contains("la cartella originale non viene toccata"), "its files stay: no guard");
        k.key(KeyCode::Char('n'));
        let _ = inst::remove(&i);
    }

    /// The newer build of the active install's variant: the note, then u downloads it, checks it,
    /// switches to it, and z goes back. The fake GitHub has b9999, its archives with the fake
    /// llama.cpp in them; it takes turns with the other tests that install b9999.
    #[test]
    fn update_to_the_newer_build_and_back() {
        let _turn = crate::tui::tests::release_turn();
        crate::fake::serve_release();
        let Some((os, arch)) = inst::platform() else { return };
        let rels = inst::releases().unwrap();
        let b9999 = rels.iter().find(|r| r.tag_name == "b9999").unwrap();
        let variant = inst::release_variants(b9999, None, os, arch)[0].variant.clone();
        let old = registered(&inst::release_name("b9000", &variant), "release", Some("b9000"));
        let target = inst::release_name("b9999", &variant);
        let had = inst::exists(&target);
        let mut k = installs(&old.name);
        k.tick_until(|k| k.draw().contains("è uscita la b9999"));
        assert!(k.draw().contains(&format!("per {variant}")), "{}", k.draw());
        k.select(&old.name).key(KeyCode::Char('u'));
        let s = k.draw();
        assert!(k.modal_open(), "{s}");
        if s.contains("già installata") {
            k.key(KeyCode::Char('s')); // another test installed it: switching is all there is to do
        } else {
            assert!(s.contains("controllo che parta") && s.contains(&format!("{} resta", old.name)), "{s}");
            k.key(KeyCode::Char('s'));
            k.tick_until(|k| {
                k.app.ctx.toasts.iter().any(|t| t.msg.contains("ora su") || t.msg.contains("non riuscito"))
            });
        }
        if k.toasted("non riuscito") {
            assert_eq!(k.ctx().state.install.as_deref(), Some(old.name.as_str()), "a failed update changes nothing");
            assert!(!inst::exists(&target) || had);
        } else {
            assert_eq!(k.app.ctx.state.install.as_deref(), Some(target.as_str()), "{:?}", k.toasts());
            assert!(k.draw().contains(&format!("prima c'era: {}", old.name)));
            k.key(KeyCode::Char('z')).key(KeyCode::Char('s'));
            assert!(k.toasted(&format!("di nuovo su {}", old.name)), "{:?}", k.toasts());
            if !had {
                let _ = inst::remove(&inst::all_installs().into_iter().find(|i| i.name == target).unwrap());
            }
        }
        let _ = inst::remove(&old);
    }

    #[test]
    fn a_staging_folder_written_to_lately_is_a_download_under_way() {
        let name = "w8-staging-test";
        let staging: PathBuf = crate::common::BASE.join("installs").join(format!(".{name}.new"));
        assert!(!inst::downloading(name));
        fs::create_dir_all(staging.join("bin")).unwrap();
        fs::write(staging.join("archive.zip"), "part").unwrap();
        assert!(inst::downloading(name));
        assert!(!inst::downloading("../escape"), "only plain names");
        let _ = fs::remove_dir_all(staging);
    }

    /// R4-11: a delete that fails leaves the active install as it was.
    #[test]
    fn a_failed_delete_keeps_the_active_install() {
        // registered under a name that is no folder name: `inst::remove` refuses it
        let dir = crate::common::BASE.join("installs").join("r4-bad-name");
        fs::create_dir_all(&dir).unwrap();
        let i = Install { name: "r4/bad".into(), ..registered("r4-bad-name", "release", None) };
        fs::write(dir.join("install.json"), serde_json::to_string(&i).unwrap()).unwrap();
        let mut k = installs("r4/bad");
        k.select("r4/bad").key(KeyCode::Char('x'));
        assert!(k.modal_open(), "{}", k.draw());
        k.key(KeyCode::Char('s'));
        assert!(k.toasted("non valido"), "{:?}", k.toasts());
        assert_eq!(k.ctx().state.install.as_deref(), Some("r4/bad"), "still the active one");
        let _ = fs::remove_dir_all(dir);
    }

    /// R4-9: an update or an install the user stopped is no failure: no error, no notification.
    #[test]
    fn a_stopped_update_or_install_is_no_failure() {
        let stopped = || Arc::new(AtomicBool::new(true));
        let mut up = Installs::new();
        up.started = true;
        up.job = Some((Task::once(|| UpMsg::Done(Err("annullato".into()))), stopped(), Transfer::new(""), false));
        let mut k = Kit::new(Box::new(up), ctx());
        k.tick_until(|k| !k.app.ctx.toasts.is_empty());
        assert!(k.toasted("aggiornamento interrotto") && !k.toasted("non riuscito"), "{:?}", k.toasts());
        let mut rel = ReleaseScreen::new();
        rel.load = None;
        rel.job = Some((Task::once(|| Fetch::Done(Err("annullato".into()))), stopped(), Transfer::new("")));
        let mut k = Kit::new(Box::new(rel), ctx());
        k.tick_until(|k| !k.app.ctx.toasts.is_empty());
        assert!(k.toasted("installazione interrotta") && !k.toasted("fallita"), "{:?}", k.toasts());
    }
}
