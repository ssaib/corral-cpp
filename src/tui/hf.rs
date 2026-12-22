//! Hugging Face: search / suggestions, then quant + mmproj choice and the download.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::widgets::*;
use super::{Act, Answer, Ctx, Ev, Fetch, Key, Screen, Task};
use crate::common::*;
use crate::hub::{self, OVERHEAD, Repo, RepoFiles};
use crate::server::Server;

type Found = Result<Vec<(&'static str, Repo)>, String>;

// -- what fits now (B19) -----------------------------------------------------------------------------

/// The memory a new model is sized with: free now on each GPU (llama.cpp spreads a model over all
/// of them by default, so they add up), the RAM available, and what the servers running here hold
/// (what stopping each would give back).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Room {
    /// bytes free per GPU
    pub free: Vec<u64>,
    pub ram: u64,
    /// (name, bytes) per server running here
    pub held: Vec<(String, u64)>,
}

/// The GPUs' free memory, the RAM, and each server's (id, running, VRAM): when it changes, `Room`
/// is read again.
type RoomKey = (Vec<u64>, u64, Vec<(u64, bool, Option<u64>)>);

/// The GPU memory a running server holds, which stopping it gives back: its VRAM as measured
/// (NVIDIA), else the size of its model files when they are on a GPU (a router: of the models it
/// has loaded on one). A server on the CPU holds none: stopping it frees RAM only.
fn held_by(ctx: &Ctx, s: &Server) -> u64 {
    if let Some(mib) = s.dash.m.vram.filter(|&v| v > 0) {
        return mib << 20;
    }
    let size = |m: &str| if m.is_empty() { 0 } else { crate::preset::model_size(Path::new(m)) };
    let info = &s.dash.info;
    if !info.router {
        // what it was started with; one adopted without its command: the model's preset
        let on_gpu = match s.command() {
            Some(cmd) => command_on_gpu(cmd),
            None => preset_on_gpu(&crate::preset::get_preset(&ctx.state, Path::new(&info.model))),
        };
        return if on_gpu { size(&info.model) + size(&info.mmproj) } else { 0 };
    }
    let loaded = |id: &str| s.dash.m.models.iter().any(|m| m.id == id && m.state == "loaded");
    let entries = ctx.state.routers.get(&info.alias).map_or(&[][..], |p| &p.models);
    entries
        .iter()
        .filter(|e| loaded(&e.id) && preset_on_gpu(&crate::router::entry_preset(&ctx.state, e)))
        .map(|e| size(&e.model))
        .sum()
}

/// A preset that puts the model on a GPU: a device other than none, layers on the GPU other than 0.
fn preset_on_gpu(p: &Preset) -> bool {
    let get = |k: &str| p.get(k).map_or("", |v| v.trim());
    get("device") != "none" && get("ngl") != "0"
}

/// A llama-server command line that puts the model on a GPU (see `preset_on_gpu`).
fn command_on_gpu(cmd: &[String]) -> bool {
    let value =
        |flags: &[&str]| cmd.windows(2).rev().find(|w| flags.contains(&w[0].as_str())).map(|w| w[1].trim().to_string());
    value(&["-dev", "--device"]).is_none_or(|d| d != "none")
        && value(&["-ngl", "--n-gpu-layers", "--gpu-layers"]).is_none_or(|n| n != "0")
}

/// Whether the selected preset of a model at `path` lets llama.cpp spread it over all the GPUs
/// (`hub::splittable`); a model with none saved runs on the defaults. No disk: the state only.
pub(crate) fn splits(ctx: &Ctx, path: &Path) -> bool {
    let named = ctx.state.presets.get(&ps(path));
    named.and_then(|n| n.get(&crate::preset::preset_name(&ctx.state, path))).is_none_or(hub::splittable)
}

/// A model not downloaded yet: it will start on the defaults.
pub(crate) fn new_model_splits() -> bool {
    hub::splittable(&Preset::new())
}

impl Room {
    /// Reads the sizes of the running servers' files: call it when they change, not every frame.
    pub fn now(ctx: &Ctx) -> Self {
        let held = ctx
            .servers
            .iter()
            .filter(|s| s.running() && s.host().is_none())
            .map(|s| (s.dash.alias().to_string(), held_by(ctx, s)))
            .filter(|(_, bytes)| *bytes > 0) // on the CPU: stopping it frees no VRAM
            .collect();
        Self { free: ctx.hw.devs.iter().map(|d| d.free << 20).collect(), ram: ctx.hw.ram, held }
    }

    /// What tells whether `now` would say something else: the GPUs' free memory and the servers.
    pub fn key(ctx: &Ctx) -> RoomKey {
        let servers = ctx.servers.iter().map(|s| (s.id, s.running(), s.dash.m.vram)).collect();
        (ctx.hw.devs.iter().map(|d| d.free).collect(), ctx.hw.ram, servers)
    }

    /// The free VRAM of all the GPUs together (llama.cpp's default: the model spread over them).
    pub fn budget(&self) -> u64 {
        self.budget_for(true)
    }

    /// The free VRAM a model gets: all the GPUs', or the roomiest one's (`split` false: a preset
    /// pinned to one device).
    pub fn budget_for(&self, split: bool) -> u64 {
        hub::budget(&self.free, split)
    }

    fn held_total(&self) -> u64 {
        self.held.iter().map(|h| h.1).sum()
    }

    /// Too big even with every server here stopped.
    pub fn too_big(&self, need: u64) -> bool {
        hub::too_big(need, self.budget() + self.held_total(), self.ram)
    }

    /// Where a model needing `need` bytes runs now, next to what's running (`split`: spread over
    /// all the GPUs, see `splits`); when it fits on the GPUs only once some servers stop, which
    /// (the fewest, the biggest first).
    pub fn label(&self, need: u64, split: bool) -> (String, u32) {
        let (label, color) = hub::fits_now(need, &self.free, split, self.ram);
        if color == OK || self.held.is_empty() {
            return (label.into(), color);
        }
        let mut held = self.held.clone();
        held.sort_by_key(|h| std::cmp::Reverse(h.1));
        let (mut freed, mut names) = (0, vec![]);
        for (name, bytes) in held {
            freed += bytes;
            names.push(name);
            if need <= self.budget_for(split) + freed {
                let who = names.join(", ");
                return (trf!("GPU after stopping {who}", "GPU fermando {who}"), SLOT);
            }
        }
        (label.into(), color)
    }

    /// The line above the lists: free memory now, and that it's next to the running models.
    pub fn summary(&self) -> String {
        let gpus = match self.free.len() {
            0 => tr!("no GPU", "nessuna GPU").to_string(),
            1 => trf!("{} of VRAM free", "VRAM libera {}", size(self.budget())),
            n => trf!("{} of VRAM free on {n} GPUs", "VRAM libera {} su {n} GPU", size(self.budget())),
        };
        let ram = trf!("{} of RAM available", "RAM disponibile {}", size(self.ram));
        match self.held.len() {
            0 => format!("{gpus} · {ram}"),
            n => trf!(
                "{gpus} · {ram} · next to the {n} models running here",
                "{gpus} · {ram} · accanto ai {n} modelli attivi qui"
            ),
        }
    }
}

/// A screen's `Room`, read again when the GPUs or the servers change.
#[derive(Default)]
pub(crate) struct Live {
    pub room: Room,
    key: Option<RoomKey>,
}

impl Live {
    /// Call from `tick`; true = it changed.
    pub fn update(&mut self, ctx: &Ctx) -> bool {
        let k = Room::key(ctx);
        if self.key.as_ref() == Some(&k) {
            return false;
        }
        self.key = Some(k);
        let room = Room::now(ctx);
        std::mem::replace(&mut self.room, room) != self.room
    }
}

pub struct Search {
    suggest: bool,
    input: TextInput,
    typing: bool, // focus on the search field (else on the results)
    task: Option<Task<Found>>,
    results: Vec<(&'static str, Repo)>,
    list: List,
    shown: String, // what the results are for
    /// the suggestions wait for the free VRAM read again (other servers may hold some now)
    wait_hw: bool,
    refreshed: bool,
    live: Live,
}

impl Search {
    pub fn new() -> Self {
        Self {
            suggest: false,
            input: TextInput::default(),
            typing: true,
            task: None,
            results: vec![],
            list: List::new(0),
            shown: String::new(),
            wait_hw: false,
            refreshed: false,
            live: Live::default(),
        }
    }

    pub fn suggest(_ctx: &Ctx) -> Self {
        Self {
            suggest: true,
            typing: false,
            wait_hw: true,
            shown: tr!("the most downloaded that run here", "i più scaricati che girano qui").into(),
            ..Self::new()
        }
    }

    fn run(&mut self) {
        let q = self.input.value.trim().to_string();
        if q.is_empty() {
            return;
        }
        self.shown = trf!("results for '{q}'", "risultati per '{q}'");
        self.task = Some(Task::once(move || hub::search(&q).map(|v| v.into_iter().map(|r| ("", r)).collect())));
        self.typing = false;
    }
}

impl Screen for Search {
    fn title(&self) -> String {
        if self.suggest {
            tr!("suggested", "suggeriti").into()
        } else {
            tr!("search Hugging Face", "cerca su Hugging Face").into()
        }
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        let action = if self.typing { tr!("search", "cerca") } else { tr!("open repo", "apri repo") };
        let mut k = vec![(KeyCode::Enter, tr!("enter", "invio"), action)];
        if !self.suggest {
            k.push((
                KeyCode::Tab,
                "tab",
                if self.typing { tr!("results", "risultati") } else { tr!("search field", "campo di ricerca") },
            ));
        }
        k.push((KeyCode::Esc, "esc", tr!("back", "indietro")));
        k
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let input_h = if self.suggest { 0 } else { 3 };
        let [top, info, body] =
            Layout::vertical([Constraint::Length(input_h), Constraint::Length(2), Constraint::Fill(1)]).areas(area);
        if !self.suggest {
            let title = tr!("search", "cerca");
            let blk = if self.typing { lit(title, SIDE) } else { panel(title, DIM) };
            let inner = blk.inner(top);
            f.render_widget(blk, top);
            if self.input.value.is_empty() && !self.typing {
                let example = tr!("e.g. 'qwen2.5 vl 7b', 'gemma coder'", "es. 'qwen2.5 vl 7b', 'gemma coder'");
                f.render_widget(Paragraph::new(sp(example, st(DIM))), inner);
            }
            self.input.draw(f, inner, self.typing);
        }
        let room = &self.live.room;
        let mut l = vec![Line::from(sp(
            trf!(
                "{} · 'Q4 on' = where the Q4_K_M version fits",
                "{} · 'Q4 su' = dove sta la versione Q4_K_M",
                room.summary()
            ),
            st(DIM),
        ))];
        if self.task.is_some() || self.wait_hw {
            l.push(Line::from(sp(
                format!("{} {}", spinner(), tr!("asking Hugging Face…", "interrogo Hugging Face…")),
                st(LOAD),
            )));
        } else if !self.shown.is_empty() {
            l.push(Line::from(sp(format!("{} · {}", self.shown, self.results.len()), st(FG))));
        }
        f.render_widget(Paragraph::new(l), info);
        if self.results.is_empty() {
            if !self.shown.is_empty() && self.task.is_none() {
                f.render_widget(Paragraph::new(sp(tr!("no results", "nessun risultato"), st(WARN))), body);
            }
            return;
        }
        let rows = self
            .results
            .iter()
            .map(|(cat, m)| {
                let (fit, color) =
                    hub::repo_need(m).map_or(("?".to_string(), DIM), |n| room.label(n, new_model_splits()));
                let mut row = if self.suggest { vec![sp(*cat, st(SLOT))] } else { vec![] };
                row.extend([
                    sp(m.id.clone(), bold(FG)),
                    cell(m.params.map_or("?".into(), |p| format!("{:.1}B", p as f64 / 1e9))),
                    cell(m.arch.clone().unwrap_or("?".into())),
                    cell(m.ctx.map_or("?".into(), |c| c.to_string())),
                    cell(hub::thousands(m.downloads)),
                    sp(fit, st(color)),
                ]);
                row
            })
            .collect();
        let mut head = if self.suggest { vec![tr!("category", "categoria")] } else { vec![] };
        head.extend([
            "repo",
            tr!("parameters", "parametri"),
            "arch",
            "ctx max",
            tr!("downloads/30d", "download/30gg"),
            tr!("Q4 on", "Q4 su"),
        ]);
        self.list.draw(f, body, &head, rows, ctx);
    }

    fn on(&mut self, ev: &Ev, _ctx: &mut Ctx) -> Act {
        if !self.suggest && click(ev).is_some_and(|_| self.input.on(ev).is_some()) {
            self.typing = true;
            return Act::None;
        }
        if self.typing {
            match self.input.on(ev) {
                Some(Edit::Submit) => {
                    self.run();
                    return Act::None;
                }
                Some(Edit::Cancel) => return Act::Pop,
                Some(Edit::Changed) => return Act::None,
                None if matches!(key(ev), Some(KeyCode::Tab | KeyCode::Down)) && !self.results.is_empty() => {
                    self.typing = false;
                    return Act::None;
                }
                // a click outside the field leaves it and goes on to the results below
                None if click(ev).is_some() => self.typing = false,
                None if matches!(ev, Ev::Key(_)) => return Act::Pass,
                None => return Act::None,
            }
        }
        if let Some(Hit::Open(i)) = self.list.on(ev) {
            return Act::Push(Box::new(RepoScreen::new(&self.results[i].1.id)));
        }
        match key(ev) {
            Some(KeyCode::Tab | KeyCode::Char('/')) if !self.suggest => {
                self.typing = true;
                Act::None
            }
            _ => Act::Pass,
        }
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if !std::mem::replace(&mut self.refreshed, true) {
            ctx.refresh_devices(); // what fits: with the VRAM free now (B19)
        }
        self.live.update(ctx);
        if self.wait_hw && ctx.devices_known() {
            self.wait_hw = false;
            let (budget, ram) = (self.live.room.budget(), self.live.room.ram);
            self.task = Some(Task::once(move || hub::suggest(budget, ram)));
        }
        if let Some(t) = self.task.as_mut()
            && let Some(r) = t.poll().pop()
        {
            self.task = None;
            match r {
                Ok(v) => {
                    self.results = v;
                    self.list = List::new(0);
                }
                Err(e) => {
                    ctx.error(trf!("Hugging Face error: {e}", "errore Hugging Face: {e}"));
                    self.typing = !self.suggest;
                }
            }
        }
        Act::None
    }
}

// -- one repo: quant, mmproj, download --------------------------------------------------

struct Download {
    task: Task<Fetch<()>>,
    cancel: Arc<AtomicBool>,
    files: Vec<(String, u64)>,
    current: usize,
    bar: Transfer,
    model: PathBuf,
    mmproj: Option<PathBuf>,
}

pub struct RepoScreen {
    repo: String,
    task: Option<Task<Result<RepoFiles, String>>>,
    files: Option<RepoFiles>,
    list: List,
    mm_default: Option<usize>,
    quant: usize,
    mmproj: Option<usize>,
    dl: Option<Download>,
    live: Live,
    refreshed: bool,
    /// the recommended quant is marked once both the files and the free memory are known
    marked: bool,
    guard: super::models::Guard,
}

impl RepoScreen {
    pub fn new(repo: &str) -> Self {
        let r = repo.to_string();
        Self {
            repo: repo.into(),
            task: Some(Task::once(move || hub::repo_files(&r))),
            files: None,
            list: List::new(0),
            mm_default: None,
            quant: 0,
            mmproj: None,
            dl: None,
            live: Live::default(),
            refreshed: false,
            marked: false,
            guard: Default::default(),
        }
    }

    fn todo(&self) -> Vec<(String, u64)> {
        let Some(rf) = &self.files else { return vec![] };
        rf.quants[self.quant].files.iter().chain(self.mmproj.map(|i| &rf.mmprojs[i])).cloned().collect()
    }

    fn check_disk(&mut self, ctx: &mut Ctx) {
        let dest = hub::repo_dir(&self.repo);
        // downloading a file again over the one a server has open (an update): not while it runs
        let users: Vec<(u64, String)> = self
            .todo()
            .iter()
            .map(|f| hub::local(&dest, &f.0))
            .filter(|p| p.exists())
            .flat_map(|p| super::models::model_users(ctx, &p))
            .fold(vec![], |mut v, u| {
                if !v.contains(&u) {
                    v.push(u);
                }
                v
            });
        let what = self.todo().first().map_or(String::new(), |f| fname(&f.0).to_string());
        if !self.guard.free(ctx, &what, users, "download") {
            return;
        }
        let total: u64 = self.todo().iter().map(|f| f.1).sum();
        let _ = std::fs::create_dir_all(&dest);
        match disk_free(&dest) {
            Some(free) if total > free => ctx.ask(
                "disk",
                Modal::ask(
                    &trf!(
                        "it needs {} but the disk has {} free, go on?",
                        "servono {} ma il disco ha {} liberi, continuo?",
                        size(total),
                        size(free)
                    ),
                    false,
                ),
            ),
            _ => self.start(),
        }
    }

    fn start(&mut self) {
        let Some(rf) = &self.files else { return };
        let files = self.todo();
        let dest = hub::repo_dir(&self.repo);
        let cancel = Arc::new(AtomicBool::new(false));
        let (repo, list, sha, stop) = (self.repo.clone(), files.clone(), rf.sha.clone(), cancel.clone());
        let task = Task::spawn(move |tx| {
            for (f, n) in &list {
                let _ = tx.send(Fetch::File(f.clone()));
                let r = hub::fetch(&repo, f, *n, sha.get(f).map(String::as_str), &mut |p| {
                    let _ = tx.send(Fetch::Prog(p));
                    !stop.load(Ordering::Relaxed)
                });
                if let Err(e) = r {
                    let _ = tx.send(Fetch::Done(Err(e)));
                    return;
                }
            }
            let _ = tx.send(Fetch::Done(Ok(())));
        });
        let model = hub::local(&dest, &rf.quants[self.quant].files[0].0);
        let mmproj = self.mmproj.map(|i| hub::local(&dest, &rf.mmprojs[i].0));
        self.dl =
            Some(Download { task, cancel, current: 0, bar: Transfer::new(fname(&files[0].0)), files, model, mmproj });
    }
}

impl Drop for RepoScreen {
    fn drop(&mut self) {
        if let Some(d) = &self.dl {
            d.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Screen for RepoScreen {
    fn title(&self) -> String {
        self.repo.clone()
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        if self.dl.is_some() {
            return vec![(KeyCode::Esc, "esc", tr!("stop the download", "interrompi download"))];
        }
        vec![
            (KeyCode::Enter, tr!("enter", "invio"), tr!("download this quantization", "scarica questa quantizzazione")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let Some(rf) = &self.files else {
            let msg = trf!("{} reading the files of {}…", "{} leggo i file di {}…", spinner(), self.repo);
            f.render_widget(Paragraph::new(sp(msg, st(LOAD))), area);
            return;
        };
        let dl_h = if self.dl.is_some() { 7 } else { 0 };
        let [info, table, dl] =
            Layout::vertical([Constraint::Length(2), Constraint::Fill(1), Constraint::Length(dl_h)]).areas(area);
        let room = &self.live.room;
        let dest = hub::repo_dir(&self.repo);
        let mm_size = self.mm_default.map_or(0, |i| rf.mmprojs[i].1);
        let mut l = vec![Line::from(sp(
            trf!(
                "{} · estimate = file{} + {} (KV ~8k ctx)",
                "{} · stima = file{} + {} (KV ~8k ctx)",
                room.summary(),
                if rf.mmprojs.is_empty() { "" } else { " + mmproj" },
                size(OVERHEAD)
            ),
            st(DIM),
        ))];
        if rf.gated {
            let gated = tr!(
                "gated repo: it needs a token (HF_TOKEN or `hf auth login`)",
                "repo gated: serve un token (HF_TOKEN o `hf auth login`)"
            );
            l.push(Line::from(sp(gated, st(WARN))));
        }
        f.render_widget(Paragraph::new(l), info);
        let rows = rf
            .quants
            .iter()
            .map(|q| {
                let need = q.size + mm_size + OVERHEAD;
                let split = q.files.first().is_none_or(|f| splits(ctx, &hub::local(&dest, &f.0)));
                let (label, color) = room.label(need, split);
                let parts = if q.files.len() > 1 { trf!("{} parts", "{} parti", q.files.len()) } else { String::new() };
                vec![
                    sp(q.quant.clone(), bold(FG)),
                    cell(size(q.size)),
                    cell(size(need)),
                    sp(label, st(color)),
                    cell(parts),
                ]
            })
            .collect();
        let head = ["quant", "file", tr!("memory estimate", "stima memoria"), tr!("runs on", "gira su"), ""];
        self.list.draw(f, table, &head, rows, ctx);
        if let Some(d) = &self.dl {
            let title = format!("download {}/{}", d.current + 1, d.files.len());
            let blk = panel(&title, LOAD);
            let inner = blk.inner(dl);
            f.render_widget(blk, dl);
            f.render_widget(Paragraph::new(d.bar.lines(inner.width as usize)), inner);
        }
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if self.guard.on(ev, ctx) {
            return Act::None;
        }
        match ev {
            Ev::Answer("mmproj", Answer::Pick(i)) => {
                let n = self.files.as_ref().map_or(0, |r| r.mmprojs.len());
                self.mmproj = (*i < n).then_some(*i);
                self.check_disk(ctx);
                return Act::None;
            }
            Ev::Answer("disk", Answer::Yes) => {
                self.start();
                return Act::None;
            }
            Ev::Answer("stop", Answer::Yes) => {
                if let Some(d) = &self.dl {
                    d.cancel.store(true, Ordering::Relaxed);
                }
                return Act::None;
            }
            Ev::Answer(..) => return Act::None,
            _ => {}
        }
        if self.dl.is_some() {
            if matches!(key(ev), Some(KeyCode::Esc | KeyCode::Char('q'))) {
                let question = tr!(
                    "stop the download? (it resumes where it left off)",
                    "interrompo il download? (riprende da dove era rimasto)"
                );
                ctx.ask("stop", Modal::ask(question, false));
                return Act::None;
            }
            return if matches!(ev, Ev::Key(_)) { Act::Pass } else { Act::None }; // Ctrl+C still quits
        }
        let Some(rf) = &self.files else { return Act::Pass };
        if let Some(Hit::Open(i)) = self.list.on(ev) {
            self.quant = i;
            if rf.mmprojs.is_empty() {
                self.mmproj = None;
                self.check_disk(ctx);
            } else {
                let mut rows: Vec<_> =
                    rf.mmprojs.iter().map(|(f, n)| vec![cell(f.clone()), sp(size(*n), st(DIM))]).collect();
                rows.push(vec![sp(tr!("none", "nessuno"), st(DIM)), cell("")]);
                let sel = self.mm_default.unwrap_or(0);
                let title = tr!("vision projector (mmproj)", "proiettore vision (mmproj)");
                ctx.ask("mmproj", Modal::choose(title, &["file", tr!("size", "dimensione")], rows, sel));
            }
            return Act::None;
        }
        Act::Pass
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if !std::mem::replace(&mut self.refreshed, true) {
            ctx.refresh_devices(); // what fits: with the memory free now (B19)
        }
        let moved = self.live.update(ctx);
        if self.guard.ready(ctx).is_some() {
            self.check_disk(ctx);
        }
        if let Some(t) = self.task.as_mut()
            && let Some(r) = t.poll().pop()
        {
            self.task = None;
            match r {
                Ok(rf) => {
                    let names: Vec<&String> = rf.mmprojs.iter().map(|m| &m.0).collect();
                    self.mm_default = hub::best_mmproj(&names);
                    self.files = Some(rf);
                }
                Err(e) => {
                    ctx.error(e);
                    return Act::Pop;
                }
            }
        }
        // marked once known, and again when a server starts or stops meanwhile (the cursor stays)
        if let Some(rf) = &self.files
            && (!self.marked || moved)
            && ctx.devices_known()
        {
            let mm = self.mm_default.map_or(0, |i| rf.mmprojs[i].1);
            // a quant already here with a preset pinned to one GPU: the recommendation counts one
            let dest = hub::repo_dir(&self.repo);
            let split = rf.quants.iter().all(|q| q.files.first().is_none_or(|f| splits(ctx, &hub::local(&dest, &f.0))));
            let rec = hub::recommend_now(&rf.quants, &self.live.room.free, split, mm);
            if !std::mem::replace(&mut self.marked, true) {
                self.list = List::new(rec.unwrap_or(0));
            }
            self.list.mark = rec;
        }
        let Some(d) = self.dl.as_mut() else { return Act::None };
        for m in d.task.poll() {
            match m {
                Fetch::File(f) => {
                    d.current = d.files.iter().position(|x| x.0 == f).unwrap_or(0);
                    d.bar = Transfer::new(fname(&f));
                }
                Fetch::Prog(p) => d.bar.update(p),
                Fetch::Done(Ok(())) => {
                    ctx.toast(
                        trf!("✓ downloaded to {}", "✓ scaricato in {}", short(&ps(&hub::repo_dir(&self.repo)))),
                        OK,
                    );
                    super::notify(&trf!("downloaded {}", "scaricato {}", fname(&ps(&d.model))));
                    let (model, mm) = (d.model.clone(), d.mmproj.clone());
                    self.dl = None;
                    return Act::Replace(Box::new(super::config::Config::new(ctx, &model, mm)));
                }
                Fetch::Done(Err(e)) => {
                    super::notify(&trf!("download failed: {e}", "download non riuscito: {e}"));
                    ctx.error(e);
                    self.dl = None;
                    return Act::None;
                }
            }
        }
        Act::None
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyCode;

    use super::*;
    use crate::dashboard::Info;
    use crate::installs::Device;
    use crate::tui::models::kit::{Kit, sleeper, sleeper_with};
    use crate::tui::tests::{ctx, gpu};

    const GIB: u64 = 1 << 30;

    fn room() -> Room {
        Room {
            free: vec![6 * GIB, 6 * GIB],
            ram: 16 * GIB,
            held: vec![("small".into(), 2 * GIB), ("big".into(), 8 * GIB)],
        }
    }

    #[test]
    fn what_fits_next_to_the_running_models() {
        let r = room();
        assert_eq!(r.budget(), 12 * GIB, "llama.cpp splits a model over both GPUs");
        assert_eq!(r.label(10 * GIB, true), ("GPU".to_string(), OK));
        assert_eq!(
            r.label(15 * GIB, true),
            ("GPU fermando big".to_string(), SLOT),
            "the fewest servers, biggest first"
        );
        assert_eq!(r.label(21 * GIB, true), ("GPU fermando big, small".to_string(), SLOT));
        assert_eq!(r.label(40 * GIB, true), ("troppo grande".to_string(), ERR), "not even with both stopped");
        assert!(r.too_big(40 * GIB) && !r.too_big(30 * GIB), "30 GiB runs on GPU+RAM once they stop");
        let s = r.summary();
        assert!(s.contains("VRAM libera 12.0 GiB su 2 GPU") && s.contains("accanto ai 2 modelli attivi qui"), "{s}");
        let alone = Room { held: vec![], ..room() };
        assert_eq!(alone.label(15 * GIB, true), ("GPU+RAM".to_string(), WARN));
        assert!(!alone.summary().contains("accanto"));
        assert_eq!(Room::default().summary(), "nessuna GPU · RAM disponibile 0 B");
    }

    #[test]
    fn the_running_servers_count_in_the_search() {
        // before its sleeper starts: a test that adopts every server in run/ would stop it
        let _servers = crate::fake::shared_servers();
        let mut c = ctx();
        c.hw.devs.push(Device { name: "Vulkan1".into(), ..gpu() });
        let m = crate::hub::models_dir().join("test__W8Room").join("W8Room-Q4_0.gguf");
        std::fs::create_dir_all(m.parent().unwrap()).unwrap();
        std::fs::write(&m, vec![7u8; 4096]).unwrap();
        c.servers.push(sleeper(Info { alias: "w8-room".into(), model: ps(&m), ..Info::default() }));
        let mut k = Kit::new(Box::new(Search::new()), c);
        k.tick();
        let s = k.draw();
        assert!(s.contains("su 2 GPU") && s.contains("accanto ai 1 modelli attivi qui"), "{s}");
        let room = Room::now(&k.app.ctx);
        assert_eq!(room.held, [("w8-room".to_string(), 4096)], "no VRAM measured: the model's size");
        assert_eq!(room.budget(), 2 * (gpu().free << 20));
        // a repo's quants: the same memory
        k.typed("qwen").key(KeyCode::Enter);
        k.tick_until(|k| k.draw().contains("unsloth/Qwen3-8B-GGUF"));
        let _ = std::fs::remove_dir_all(m.parent().unwrap());
    }

    #[test]
    fn a_repo_marks_the_quant_for_the_memory_free_now() {
        let mut c = ctx();
        c.hw.devs.push(Device { name: "Vulkan1".into(), ..gpu() });
        let mut k = Kit::new(Box::new(RepoScreen::new("test/Download-GGUF")), c);
        k.tick_until(|k| k.draw().contains("Q4_K_M"));
        k.tick();
        let s = k.draw();
        assert!(s.contains("su 2 GPU") && s.contains("●"), "{s}");
        // another server takes the VRAM meanwhile: no quant fits on the GPUs any more
        for d in &mut k.ctx().hw.devs {
            d.free = 1;
        }
        k.tick();
        assert!(!k.draw().contains("●"), "{}", k.draw());
    }

    /// R4-10: a server on the CPU (-ngl 0, or -dev none) holds no VRAM: stopping it isn't offered
    /// as the way to fit a model on the GPUs.
    #[test]
    fn servers_on_the_cpu_free_no_vram() {
        let _servers = crate::fake::shared_servers();
        let mut c = ctx();
        let m = crate::hub::models_dir().join("test__R4Cpu").join("R4Cpu-Q4_0.gguf");
        std::fs::create_dir_all(m.parent().unwrap()).unwrap();
        std::fs::write(&m, vec![7u8; 4096]).unwrap();
        let info = |alias: &str| Info { alias: alias.into(), model: ps(&m), ..Info::default() };
        let args = |more: &[&str]| {
            let mut v = vec!["-m".to_string(), ps(&m)];
            v.extend(more.iter().map(|s| s.to_string()));
            v
        };
        c.servers.push(sleeper_with(info("r4-gpu"), &args(&[])));
        c.servers.push(sleeper_with(info("r4-cpu"), &args(&["-ngl", "0"])));
        c.servers.push(sleeper_with(info("r4-nodev"), &args(&["-dev", "none"])));
        let room = Room::now(&c);
        assert_eq!(room.held, [("r4-gpu".to_string(), 4096)], "only the one on a GPU");
        assert!(command_on_gpu(&args(&["-ngl", "99"])) && !command_on_gpu(&args(&["--n-gpu-layers", "0"])));
        let p = |k: &str, v: &str| Preset::from([(k.to_string(), v.to_string())]);
        assert!(
            preset_on_gpu(&Preset::new()) && !preset_on_gpu(&p("device", "none")) && !preset_on_gpu(&p("ngl", "0"))
        );
        let _ = std::fs::remove_dir_all(m.parent().unwrap());
    }

    /// R2-11: a model whose preset is pinned to one GPU is sized on that GPU, not on all of them.
    #[test]
    fn a_preset_pinned_to_one_gpu_is_sized_on_it() {
        let mut c = ctx();
        let m = crate::hub::models_dir().join("test__R4Pin").join("R4Pin-Q4_0.gguf");
        assert!(splits(&c, &m), "nothing saved: the defaults spread it");
        let mut p = crate::preset::get_preset(&c.state, &m);
        p.insert("device".into(), "Vulkan1".into());
        crate::preset::put_preset(&mut c.state, &m, &p).unwrap();
        assert!(!splits(&c, &m), "pinned to Vulkan1");
        let r = Room { held: vec![], ..room() };
        assert_eq!(r.label(10 * GIB, true).0, "GPU", "12 GiB over both");
        assert_eq!(r.label(10 * GIB, false).0, "GPU+RAM", "6 GiB on the one it's pinned to");
    }
}
