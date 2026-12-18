//! Local models (every source, size, last use, delete, update check, extra folders, orphaned
//! presets) and the named presets of one model (pick, create, rename, duplicate, delete, export, import).

use std::path::{Path, PathBuf};

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::widgets::*;
use super::{Act, Answer, Ctx, Ev, Key, Screen, Task, answer, config, disk, hf};
use crate::common::*;
use crate::installs::{self as inst, Install};
use crate::models::{self, Imported, Local, Update};
use crate::server::Server;
use crate::{preset, router};

type Checked = Result<(String, Update), String>;
/// The models found, and whether each has an mmproj next to it.
type Found = (Vec<Local>, Vec<bool>);

// -- in use: the servers running here that hold a file (B14) ----------------------------------------

/// The command lines of this computer's running servers, program first, as `installs::in_use` and
/// `models::in_use` read them: (server id, its name, command).
// TODO(Server::command): once server.rs has `Server::command()`, `command_of` is that call; this
// rebuilds the command from what the dashboard knows (install, model, mmproj, the preset's draft
// and LoRA, a router's INI and profile).
pub(crate) fn running_cmds(ctx: &Ctx) -> Vec<(u64, String, Vec<String>)> {
    let insts = inst::all_installs();
    ctx.servers
        .iter()
        .filter(|s| s.running() && s.host().is_none())
        .map(|s| (s.id, s.dash.alias().to_string(), command_of(ctx, s, &insts)))
        .collect()
}

fn command_of(ctx: &Ctx, s: &Server, insts: &[Install]) -> Vec<String> {
    let info = &s.dash.info;
    let prog = insts.iter().find(|i| i.name == info.install).map_or_else(String::new, |i| ps(&inst::server(i)));
    let mut cmd = vec![prog];
    let files = |cmd: &mut Vec<String>, p: &Preset| {
        for (key, flag) in [("mmproj", "--mmproj"), ("draft", "-md"), ("lora", "--lora")] {
            if let Some(v) = p.get(key).filter(|v| !v.is_empty()) {
                cmd.extend([flag.to_string(), v.clone()]);
            }
        }
    };
    if info.router {
        // the INI written at its start names its models; the profile too, should the file be gone
        for e in ctx.state.routers.get(&info.alias).map_or(&[][..], |p| &p.models) {
            files(&mut cmd, &router::entry_preset(&ctx.state, e));
            cmd.extend(["-m".to_string(), e.model.clone()]);
        }
        cmd.extend(["--models-preset".to_string(), ps(&router::ini_path(&info.alias))]);
        return cmd;
    }
    files(&mut cmd, &preset::get_preset(&ctx.state, Path::new(&info.model)));
    cmd.extend(["-m".to_string(), info.model.clone()]);
    if !info.mmproj.is_empty() {
        cmd.extend(["--mmproj".to_string(), info.mmproj.clone()]);
    }
    cmd
}

/// The servers running here that use model `m` (any of its files): (id, name).
pub(crate) fn model_users(ctx: &Ctx, m: &Path) -> Vec<(u64, String)> {
    let cmds = running_cmds(ctx);
    let uses = |c: &Vec<String>| models::in_use_with(m, std::slice::from_ref(c), &[]);
    cmds.into_iter().filter(|(_, _, c)| uses(c)).map(|(id, name, _)| (id, name)).collect()
}

/// The servers running here started from install `i`: (id, name).
pub(crate) fn install_users(ctx: &Ctx, i: &Install) -> Vec<(u64, String)> {
    let cmds = running_cmds(ctx);
    let uses = |c: &Vec<String>| inst::in_use(i, std::slice::from_ref(c));
    cmds.into_iter().filter(|(_, _, c)| uses(c)).map(|(id, name, _)| (id, name)).collect()
}

/// The question a `Guard` asks.
pub(crate) const STOP_USERS: &str = "stop-users";

/// The in-use guard of a screen that deletes or replaces files a server may hold open (B14): while
/// servers of this computer use them the action is refused, with the offer to stop those servers;
/// once they have all ended the screen gets the action back (`ready`) to ask again.
#[derive(Default)]
pub(crate) struct Guard {
    asked: Vec<u64>,            // the servers the question names
    waiting: Vec<u64>,          // asked to stop, not ended yet
    then: Option<&'static str>, // the action to offer again
}

impl Guard {
    /// true = nobody uses `what`: go on. Otherwise says who does and asks to stop them.
    pub fn free(&mut self, ctx: &mut Ctx, what: &str, users: Vec<(u64, String)>, then: &'static str) -> bool {
        if users.is_empty() {
            return true;
        }
        let mut body = vec![Line::from(sp(
            tr!(
                "servers running here use it: deleting or replacing it now would fail, or pull it from under them",
                "lo usano server attivi qui: cancellarlo o sostituirlo ora fallirebbe, o glielo toglierebbe da sotto"
            ),
            st(FG),
        ))];
        for (id, name) in &users {
            let at = ctx.servers.iter().find(|s| s.id == *id).map_or("", |s| s.dash.endpoint());
            body.push(Line::from(vec![sp("  ● ", st(OK)), sp(name.clone(), bold(FG)), sp(format!("  {at}"), st(DIM))]));
        }
        body.push(Line::default());
        body.push(Line::from(sp(tr!("Stop them? (then I ask again)", "Li fermo? (poi te lo richiedo)"), st(FG))));
        let title = trf!("{what} is in use", "{what} è in uso");
        ctx.ask(STOP_USERS, Modal::confirm(&title, body, false).with_color(ERR));
        self.asked = users.into_iter().map(|u| u.0).collect();
        self.then = Some(then);
        false
    }

    /// The answer to the question; true = it was this guard's.
    pub fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> bool {
        let Ev::Answer(STOP_USERS, a) = ev else { return false };
        let asked = std::mem::take(&mut self.asked);
        if *a != Answer::Yes {
            self.then = None;
            return true;
        }
        for s in ctx.servers.iter_mut().filter(|s| asked.contains(&s.id)) {
            s.stop();
        }
        let n = asked.len();
        ctx.toast(trf!("stopping {n} servers…", "fermo {n} server…"), WARN);
        self.waiting = asked;
        true
    }

    /// The action to offer again once every server asked to stop has ended (call it from `tick`).
    pub fn ready(&mut self, ctx: &Ctx) -> Option<&'static str> {
        if self.waiting.is_empty() || ctx.servers.iter().any(|s| self.waiting.contains(&s.id) && s.running()) {
            return None;
        }
        self.waiting.clear();
        self.then.take()
    }
}

// -- the list ---------------------------------------------------------------------------------------

pub struct Models {
    list: List,
    rows: Vec<Local>,
    vision: Vec<bool>,
    scan: Option<Task<Found>>, // the folders and caches being read (they can be slow, P6)
    scanned: bool,             // rows holds a finished scan
    check: Option<Task<Checked>>,
    plan: Vec<PathBuf>,      // files the pending delete removes
    target: Option<PathBuf>, // the model of the pending delete / update
    repo: String,            // repo of the pending update
    dir: usize,              // extra folder pending removal
    filter: String,          // `/`: words to look for in name, folder, quant, tags
    guard: Guard,
}

impl Models {
    pub fn new(ctx: &Ctx) -> Self {
        let mut s = Self {
            list: List::new(0),
            rows: vec![],
            vision: vec![],
            scan: None,
            scanned: false,
            check: None,
            plan: vec![],
            target: None,
            repo: String::new(),
            dir: 0,
            filter: String::new(),
            guard: Guard::default(),
        };
        s.reload(ctx);
        s
    }

    /// Read the folders again, in the background; the rows shown stay until it's done.
    fn reload(&mut self, ctx: &Ctx) {
        let state = ctx.state.clone();
        self.scan = Some(Task::once(move || {
            let rows = models::scan(&state);
            let vision = rows.iter().map(|r| !preset::mmprojs_near(&r.path).is_empty()).collect();
            (rows, vision)
        }));
    }

    /// The rows shown, in their order (favorites first, the filter applied): indexes into `rows`.
    fn view(&self, ctx: &Ctx) -> Vec<usize> {
        models::listed(&ctx.state, &self.rows, &self.filter)
    }

    /// Select the row of `path`, if it's shown.
    fn select(&mut self, ctx: &Ctx, path: &Path) -> bool {
        let view = self.view(ctx);
        self.list.set_len(view.len());
        match view.iter().position(|&i| self.rows[i].path == path) {
            Some(at) => {
                self.list.sel = at;
                true
            }
            None => false,
        }
    }

    fn scanned(&mut self, (rows, vision): Found, ctx: &Ctx) {
        let sel = self.selected(ctx).map(|r| r.path.clone());
        (self.rows, self.vision, self.scanned) = (rows, vision, true);
        let last = ctx.state.last_model.as_ref().map(PathBuf::from);
        // the one selected before, or (first time) the last used
        if !sel.is_some_and(|p| self.select(ctx, &p)) && !last.is_some_and(|p| self.select(ctx, &p)) {
            self.list.sel = 0;
        }
    }

    fn selected(&self, ctx: &Ctx) -> Option<&Local> {
        self.view(ctx).get(self.list.sel).map(|&i| &self.rows[i])
    }

    /// Enter: a model with several presets opens their list, otherwise the editor.
    fn open(&self, m: &Path, ctx: &Ctx) -> Act {
        if preset::preset_names(&ctx.state, m).len() > 1 {
            Act::Push(Box::new(Presets::new(m)))
        } else {
            Act::Push(Box::new(config::Config::new(ctx, m, None)))
        }
    }

    fn ask_delete(&mut self, ctx: &mut Ctx, path: &Path) {
        let Some((managed, source)) = self.rows.iter().find(|m| m.path == path).map(|m| (m.managed, m.source)) else {
            return;
        };
        if !managed {
            return ctx.toast(
                trf!(
                    "{source} manages it: delete it there (here I only read it)",
                    "lo gestisce {source}: cancellalo da lì (qui lo leggo soltanto)"
                ),
                WARN,
            );
        }
        self.target = Some(path.to_path_buf());
        if !self.guard.free(ctx, fname(&ps(path)), model_users(ctx, path), "delete") {
            return;
        }
        self.plan = models::delete_plan(&ctx.state, path, &self.rows);
        let total: u64 = self.plan.iter().map(|f| std::fs::metadata(f).map_or(0, |x| x.len())).sum();
        let mut body: Vec<Line<'static>> =
            self.plan.iter().map(|f| Line::from(cell(format!("  {}", short(&ps(f)))))).collect();
        let n = preset::preset_names(&ctx.state, path).len();
        let saved = ctx.state.presets.contains_key(&ps(path));
        body.push(Line::default());
        if saved {
            body.push(Line::from(sp(trf!("and its presets ({n})", "e i suoi preset ({n})"), st(DIM))));
        }
        let question = trf!(
            "frees {} · it can't be undone. Delete it?",
            "libera {} · non si può annullare. Elimino?",
            size(total)
        );
        body.push(Line::from(sp(question, st(FG))));
        ctx.ask("delete", Modal::confirm(tr!("delete model", "elimina modello"), body, false));
    }

    /// Open the repo to download the model again, unless a server holds the file now.
    fn update(&mut self, ctx: &mut Ctx) -> Act {
        let Some(m) = self.target.clone() else { return Act::None };
        if !self.guard.free(ctx, fname(&ps(&m)), model_users(ctx, &m), "update") {
            return Act::None;
        }
        Act::Push(Box::new(hf::RepoScreen::new(&self.repo)))
    }

    fn ask_dirs(&self, ctx: &mut Ctx) {
        let mut rows: Vec<_> =
            ctx.state.model_dirs.iter().map(|d| vec![cell(d.clone()), sp(tr!("remove", "rimuovi"), st(DIM))]).collect();
        rows.push(vec![sp(tr!("+ add a folder…", "+ aggiungi cartella…"), st(OK)), cell("")]);
        let sel = rows.len() - 1;
        let title = tr!("extra model folders", "cartelle modelli extra");
        ctx.ask("dirs", Modal::choose(title, &[tr!("folder", "cartella"), ""], rows, sel));
    }

    fn answer(&mut self, tag: &str, a: &Answer, ctx: &mut Ctx) -> Act {
        match (tag, a) {
            ("delete", Answer::Yes) => {
                let Some(m) = self.target.take() else { return Act::None };
                match models::delete(&mut ctx.state, &m, &self.plan) {
                    Ok(()) => ctx.toast(trf!("deleted {}", "eliminato {}", fname(&ps(&m))), OK),
                    Err(e) => ctx.error(e),
                }
                self.reload(ctx);
            }
            ("update", Answer::Yes) => return self.update(ctx),
            ("filter", Answer::Text(t)) => {
                let sel = self.selected(ctx).map(|r| r.path.clone());
                self.filter = t.trim().to_string();
                if !sel.is_some_and(|p| self.select(ctx, &p)) {
                    self.list.sel = 0;
                }
            }
            ("tags", Answer::Text(t)) => {
                if let Some(m) = self.target.take() {
                    models::set_tags(&mut ctx.state, &m, t);
                    ctx.save();
                }
            }
            ("dirs", Answer::Pick(i)) if *i < ctx.state.model_dirs.len() => {
                self.dir = *i;
                let dir = &ctx.state.model_dirs[*i];
                let q = trf!(
                    "stop looking for models in {dir}? (the files stay)",
                    "smetto di cercare modelli in {dir}? (i file restano)"
                );
                ctx.ask("rmdir", Modal::ask(&q, true));
            }
            ("dirs", Answer::Pick(_)) => ctx.ask(
                "adddir",
                Modal::prompt(
                    tr!("add a model folder", "aggiungi cartella modelli"),
                    tr!(
                        "a folder with .gguf files (subfolders too)",
                        "cartella con file .gguf (anche in sottocartelle)"
                    ),
                    "~/",
                ),
            ),
            ("adddir", Answer::Text(t)) if !t.is_empty() => {
                let p = expand(t);
                if !p.is_dir() {
                    ctx.error(trf!("{} is not a folder", "{} non è una cartella", p.display()));
                } else if !ctx.state.model_dirs.contains(&ps(&p)) {
                    ctx.state.model_dirs.push(ps(&p));
                    ctx.save();
                    self.reload(ctx);
                    ctx.toast(trf!("added {}", "aggiunta {}", p.display()), OK);
                }
            }
            ("rmdir", Answer::Yes) if self.dir < ctx.state.model_dirs.len() => {
                ctx.state.model_dirs.remove(self.dir);
                ctx.save();
                self.reload(ctx);
            }
            ("orphans", Answer::Yes) => match models::drop_orphans(&mut ctx.state) {
                Ok(n) => ctx.toast(
                    trf!(
                        "removed the data of models no longer there: {n}",
                        "tolti i dati dei modelli non più presenti: {n}"
                    ),
                    OK,
                ),
                Err(e) => ctx.error(e),
            },
            _ => {}
        }
        Act::None
    }

    fn favorite(&mut self, ctx: &mut Ctx) {
        let Some(m) = self.selected(ctx).map(|m| m.path.clone()) else { return };
        let on = models::toggle_favorite(&mut ctx.state, &m);
        ctx.save();
        self.select(ctx, &m); // it moved: the selection follows it
        let name = fname(&ps(&m)).to_string();
        let msg = if on {
            trf!("★ {name}: favorite, listed first", "★ {name}: preferito, in cima alla lista")
        } else {
            trf!("{name}: no longer a favorite", "{name}: non più preferito")
        };
        ctx.toast(msg, OK);
    }

    fn ask_tags(&mut self, ctx: &mut Ctx) {
        let Some(m) = self.selected(ctx).map(|m| m.path.clone()) else { return };
        let now = models::tags_of(&ctx.state, &m).join(", ");
        let title = trf!("tags of {}", "etichette di {}", fname(&ps(&m)));
        let hint = tr!(
            "words of your own, with commas between them (empty = none); / finds them",
            "parole tue, separate da virgole (vuoto = nessuna); / le trova"
        );
        self.target = Some(m);
        ctx.ask("tags", Modal::prompt(&title, hint, &now));
    }

    fn orphans(ctx: &mut Ctx) {
        let o = models::orphans(&ctx.state);
        if o.is_empty() {
            return ctx.toast(tr!("no orphaned presets", "nessun preset orfano"), OK);
        }
        let mut body: Vec<Line<'static>> =
            o.iter().take(12).map(|m| Line::from(cell(format!("  {}", short(m))))).collect();
        if o.len() > 12 {
            body.push(Line::from(sp(trf!("  … and {} more", "  … e altri {}", o.len() - 12), st(DIM))));
        }
        body.push(Line::default());
        body.push(Line::from(sp(
            tr!(
                "these files are gone: remove their presets, last use, star and tags?",
                "questi file non esistono più: tolgo i loro preset, l'ultimo uso, la stella e le etichette?"
            ),
            st(FG),
        )));
        ctx.ask("orphans", Modal::confirm(tr!("orphaned presets", "preset orfani"), body, false));
    }
}

impl Screen for Models {
    fn title(&self) -> String {
        tr!("local models", "modelli locali").into()
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::Enter, tr!("enter", "invio"), tr!("set up and start", "configura e avvia")),
            (KeyCode::Char('p'), "p", tr!("presets", "preset")),
            (KeyCode::Char('u'), "u", tr!("updates", "aggiornamenti")),
            (KeyCode::Char('x'), "x", tr!("delete", "elimina")),
            (KeyCode::Char('/'), "/", tr!("filter", "filtra")),
            (KeyCode::Char('*'), "*", tr!("favorite", "preferito")),
            (KeyCode::Char('t'), "t", tr!("tags", "etichette")),
            (KeyCode::Char('D'), "D", tr!("disk", "disco")),
            (KeyCode::Char('c'), "c", tr!("search HF", "cerca su HF")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]
    }

    fn more_keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::Char('f'), "f", tr!("extra model folders", "cartelle modelli extra")),
            (KeyCode::Char('X'), "X", tr!("orphaned presets", "preset orfani")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        if !self.scanned {
            let msg = tr!(
                "looking for models in models/, your folders and the caches…",
                "cerco i modelli in models/, nelle tue cartelle e nelle cache…"
            );
            f.render_widget(Paragraph::new(sp(format!("{} {msg}", spinner()), st(LOAD))), area);
            return;
        }
        if self.rows.is_empty() {
            let t = vec![
                Line::from(sp(
                    tr!(
                        "no models in models/ or in the known caches (llama.cpp, Hugging Face, LM Studio)",
                        "nessun modello in models/ né nelle cache note (llama.cpp, Hugging Face, LM Studio)"
                    ),
                    st(WARN),
                )),
                Line::from(sp(
                    tr!(
                        "press c to search for one on Hugging Face, f to add a folder",
                        "premi c per cercarne uno su Hugging Face, f per aggiungere una cartella"
                    ),
                    st(DIM),
                )),
            ];
            f.render_widget(Paragraph::new(t), area);
            return;
        }
        let [info, table] = Layout::vertical([Constraint::Length(2), Constraint::Fill(1)]).areas(area);
        let view = self.view(ctx);
        self.list.mark = view.iter().position(|&i| Some(ps(&self.rows[i].path)) == ctx.state.last_model);
        let mine: u64 = self.rows.iter().filter(|r| r.managed).map(|r| r.size).sum();
        let status = if self.check.is_some() {
            sp(
                format!("   {} {}", spinner(), tr!("comparing with Hugging Face…", "confronto con Hugging Face…")),
                st(LOAD),
            )
        } else {
            sp("", st(DIM))
        };
        let mut head = vec![
            sp(
                trf!(
                    "{} models · {} on disk",
                    "{} modelli · {} su disco",
                    self.rows.len(),
                    size(models::total_size(&self.rows))
                ),
                st(FG),
            ),
            sp(
                trf!(
                    " ({} of it in Corral's/your folders, the rest in the caches)",
                    " (di cui {} nelle cartelle di Corral/tue, il resto nelle cache)",
                    size(mine)
                ),
                st(DIM),
            ),
        ];
        if !self.filter.is_empty() {
            head.push(sp(
                trf!(
                    "   / «{}»: {} shown (esc clears)",
                    "   / «{}»: {} mostrati (esc azzera)",
                    self.filter,
                    view.len()
                ),
                bold(CYAN),
            ));
        }
        head.push(status);
        f.render_widget(Paragraph::new(Line::from(head)), info);
        if view.is_empty() {
            let msg = trf!("nothing matches «{}»", "nessun modello per «{}»", self.filter);
            f.render_widget(Paragraph::new(sp(msg, st(WARN))), table);
            return;
        }
        let tick = |b: bool| sp(if b { "✓" } else { "" }, st(OK));
        let rows = view
            .iter()
            .map(|&i| {
                let (r, v) = (&self.rows[i], self.vision[i]);
                let key = ps(&r.path);
                let names = preset::preset_names(&ctx.state, &r.path);
                let saved =
                    ctx.state.presets.get(&key).is_some_and(|n| n.values().any(|p| !p.is_empty()) || n.len() > 1);
                let pre = match names.len() {
                    _ if !saved => String::new(),
                    1 => names[0].clone(),
                    n => format!("{} (+{})", preset::preset_name(&ctx.state, &r.path), n - 1),
                };
                let used =
                    ctx.state.last_used.get(&key).map_or(String::new(), |s| s.get(..16).unwrap_or(s).to_string());
                // running here now (U4): where it answers
                let up = config::running_copy(ctx, &r.path).map_or(String::new(), |s| {
                    let port = s.dash.info.endpoint.rsplit(':').next().unwrap_or("");
                    format!("● :{port}")
                });
                let star = if models::is_favorite(&ctx.state, &r.path) { "★" } else { "" };
                let tags: Vec<String> = models::tags_of(&ctx.state, &r.path).iter().map(|t| format!("#{t}")).collect();
                vec![
                    sp(star, bold(WARN)),
                    sp(fname(&key).to_string(), bold(FG)),
                    sp(tags.join(" "), st(CYAN)),
                    sp(up, bold(OK)),
                    sp(r.source, st(if r.managed { SIDE } else { CYAN })),
                    sp(r.folder.clone(), st(DIM)),
                    cell(size(r.size)),
                    cell(used),
                    cell(pre),
                    tick(v),
                ]
            })
            .collect();
        let head = [
            "★",
            tr!("model", "modello"),
            tr!("tags", "etichette"),
            tr!("running", "attivo"),
            tr!("source", "sorgente"),
            tr!("folder", "cartella"),
            tr!("size", "dimensione"),
            tr!("last used", "ultimo uso"),
            "preset",
            "vision",
        ];
        self.list.draw(f, table, &head, rows, ctx);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if self.guard.on(ev, ctx) {
            return Act::None;
        }
        if let Ev::Answer(tag, a) = ev {
            return self.answer(tag, a, ctx);
        }
        self.list.set_len(self.view(ctx).len());
        if let Some(Hit::Open(_)) = self.list.on(ev) {
            let Some(m) = self.selected(ctx).map(|m| m.path.clone()) else { return Act::None };
            return self.open(&m, ctx);
        }
        match key(ev) {
            Some(KeyCode::Char('c')) => return Act::Push(Box::new(hf::Search::new())),
            Some(KeyCode::Char('D')) => return Act::Push(Box::new(disk::Disk::new(ctx))),
            Some(KeyCode::Char('p')) => {
                if let Some(m) = self.selected(ctx) {
                    return Act::Push(Box::new(Presets::new(&m.path)));
                }
            }
            Some(KeyCode::Char('u')) if self.check.is_none() => {
                if let Some(m) = self.selected(ctx) {
                    if models::hf_origin(&m.path).is_none() {
                        ctx.toast(
                            tr!(
                                "I can only check the models Corral downloaded (models/ folder)",
                                "posso verificare solo i modelli scaricati da Corral (cartella models/)"
                            ),
                            WARN,
                        );
                    } else {
                        let p = m.path.clone();
                        self.target = Some(p.clone());
                        self.check = Some(Task::once(move || models::check_update(&p)));
                    }
                }
            }
            Some(KeyCode::Char('x')) => {
                if let Some(m) = self.selected(ctx).map(|m| m.path.clone()) {
                    self.ask_delete(ctx, &m);
                }
            }
            Some(KeyCode::Char('/')) => ctx.ask("filter", filter_prompt(&self.filter)),
            Some(KeyCode::Char('*')) => self.favorite(ctx),
            Some(KeyCode::Char('t')) => self.ask_tags(ctx),
            Some(KeyCode::Esc) if !self.filter.is_empty() => {
                let sel = self.selected(ctx).map(|r| r.path.clone());
                self.filter.clear();
                if let Some(p) = sel {
                    self.select(ctx, &p);
                }
            }
            Some(KeyCode::Char('f')) => self.ask_dirs(ctx),
            Some(KeyCode::Char('X')) => Self::orphans(ctx),
            _ => return Act::Pass,
        }
        Act::None
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if let Some(found) = answer(&mut self.scan) {
            self.scanned(found, ctx);
        }
        match self.guard.ready(ctx) {
            Some("delete") => {
                if let Some(m) = self.target.clone() {
                    self.ask_delete(ctx, &m);
                }
            }
            Some("update") => return self.update(ctx),
            _ => {}
        }
        if let Some(t) = self.check.as_mut()
            && let Some(r) = t.poll().pop()
        {
            self.check = None;
            match r {
                Ok((repo, Update::Same)) => ctx.toast(
                    trf!(
                        "✓ up to date: same as {repo} on Hugging Face",
                        "✓ aggiornato: uguale a {repo} su Hugging Face"
                    ),
                    OK,
                ),
                Ok((repo, Update::Changed(files))) => {
                    let mut body: Vec<Line<'static>> =
                        files.iter().map(|f| Line::from(cell(format!("  {f}")))).collect();
                    body.push(Line::default());
                    body.push(Line::from(sp(
                        tr!(
                            "open the repo to download it again? (the current file stays until the new one is complete)",
                            "apro il repo per riscaricarlo? (il file attuale resta finché il nuovo non è completo)"
                        ),
                        st(FG),
                    )));
                    self.repo = repo.clone();
                    ctx.ask(
                        "update",
                        Modal::confirm(&trf!("new version on {repo}", "nuova versione su {repo}"), body, true),
                    );
                }
                Err(e) => ctx.error(trf!("update check: {e}", "verifica aggiornamenti: {e}")),
            }
        }
        Act::None
    }

    fn resume(&mut self, ctx: &mut Ctx) {
        self.reload(ctx); // a download or a launch changes the list / last use
    }
}

// -- named presets ------------------------------------------------------------------------------

pub struct Presets {
    model: PathBuf,
    list: List,
    names: Vec<String>,
    /// a preset file read for import, waiting for the user to confirm what it sets (B16)
    importing: Option<Imported>,
}

impl Presets {
    pub fn new(model: &Path) -> Self {
        Self { model: model.into(), list: List::new(0), names: vec![], importing: None }
    }

    /// Read a preset file; one that sets values beyond how the model runs (flags of its own, who
    /// can reach the server, its key, other computers, files) shows them and asks first.
    fn import(&mut self, ctx: &mut Ctx, file: &Path) {
        let imp = match models::read_import(&ctx.state, &self.model, file) {
            Ok(imp) => imp,
            Err(e) => return ctx.error(e),
        };
        if imp.sensitive.is_empty() && imp.missing.is_empty() {
            return self.add(ctx, imp);
        }
        let cur = preset::preset_name(&ctx.state, &self.model);
        let mut body: Vec<Line<'static>> = vec![];
        if !imp.sensitive.is_empty() {
            body.push(Line::from(sp(
                tr!(
                    "it sets values that change more than how the model runs:",
                    "imposta valori che cambiano più di come gira il modello:"
                ),
                st(FG),
            )));
            for (k, v) in &imp.sensitive {
                let path = models::PATH_KEYS.contains(&k.as_str());
                let shown = if k == "api_key" { "••••••".to_string() } else { v.clone() };
                let mut l = vec![sp(format!("  {k} = "), bold(if path { FG } else { WARN })), sp(shown, st(FG))];
                if path {
                    l.push(sp(tr!("  (a file of this computer)", "  (un file di questo computer)"), st(DIM)));
                }
                body.push(Line::from(l));
            }
        }
        for m in &imp.missing {
            body.push(Line::from(sp(format!("  ✖ {m}"), st(DIM))));
        }
        if imp.dropped > 0 {
            let n = imp.dropped;
            body.push(Line::from(sp(
                trf!("  {n} unknown or invalid values left out", "  {n} valori sconosciuti o non validi tralasciati"),
                st(DIM),
            )));
        }
        body.push(Line::default());
        body.push(Line::from(sp(
            trf!(
                "Import it as «{}»? It won't be selected: the model keeps «{cur}».",
                "Lo importo come «{}»? Non viene selezionato: il modello resta con «{cur}».",
                imp.name
            ),
            st(FG),
        )));
        let title = trf!("import «{}»", "importa «{}»", imp.name);
        self.importing = Some(imp);
        ctx.ask("import-ok", Modal::confirm(&title, body, false));
    }

    fn add(&mut self, ctx: &mut Ctx, imp: Imported) {
        let r = models::add_import(&mut ctx.state, &self.model, &imp);
        let left = imp.dropped + imp.missing.len();
        let skipped =
            if left > 0 { trf!(" · {left} values ignored", " · {left} valori ignorati") } else { String::new() };
        let name = imp.name;
        self.done(ctx, r, trf!("✓ imported \"{name}\"{skipped}", "✓ importato \"{name}\"{skipped}"));
    }

    fn name(&self) -> String {
        self.names.get(self.list.sel).cloned().unwrap_or_default()
    }

    fn values(&self, ctx: &Ctx, name: &str) -> Preset {
        ctx.state.presets.get(&ps(&self.model)).and_then(|n| n.get(name)).cloned().unwrap_or_default()
    }

    fn done(&mut self, ctx: &mut Ctx, r: Result<(), String>, ok: String) {
        match r {
            Ok(()) => {
                ctx.save();
                ctx.toast(ok, OK);
            }
            Err(e) => ctx.error(e),
        }
        let sel = preset::preset_name(&ctx.state, &self.model);
        self.names = preset::preset_names(&ctx.state, &self.model);
        self.list.sel = self.names.iter().position(|n| *n == sel).unwrap_or(0);
    }

    fn answer(&mut self, tag: &str, a: &Answer, ctx: &mut Ctx) {
        let (m, cur) = (self.model.clone(), self.name());
        let s = &mut ctx.state;
        match (tag, a) {
            ("new", Answer::Text(t)) if !t.is_empty() => {
                let r = preset::add_preset(s, &m, t, Preset::new());
                self.done(ctx, r, trf!("created \"{t}\" (default values)", "creato \"{t}\" (valori di default)"));
            }
            ("dup", Answer::Text(t)) if !t.is_empty() => {
                let values = self.values(ctx, &cur);
                let r = preset::add_preset(&mut ctx.state, &m, t, values);
                self.done(ctx, r, trf!("\"{cur}\" copied to \"{t}\"", "\"{cur}\" duplicato in \"{t}\""));
            }
            ("rename", Answer::Text(t)) if !t.is_empty() && *t != cur => {
                let r = preset::rename_preset(s, &m, &cur, t);
                self.done(ctx, r, trf!("\"{cur}\" is now called \"{t}\"", "\"{cur}\" ora si chiama \"{t}\""));
            }
            ("delete", Answer::Yes) => {
                let r = preset::delete_preset(s, &m, &cur);
                self.done(ctx, r, trf!("deleted \"{cur}\"", "eliminato \"{cur}\""));
            }
            ("export", Answer::Text(t)) if !t.is_empty() => {
                let dest = expand(t);
                match models::export_preset(s, &m, &cur, &dest) {
                    Ok(()) => ctx.toast(trf!("✓ exported to {}", "✓ esportato in {}", dest.display()), OK),
                    Err(e) => ctx.error(e),
                }
            }
            ("import", Answer::Text(t)) if !t.is_empty() => self.import(ctx, &expand(t)),
            ("import-ok", Answer::Yes) => {
                if let Some(imp) = self.importing.take() {
                    self.add(ctx, imp);
                }
            }
            ("import-ok", _) => self.importing = None,
            _ => {}
        }
    }

    fn select(&self, ctx: &mut Ctx) {
        preset::select_preset(&mut ctx.state, &self.model, &self.name());
        ctx.save();
    }
}

impl Screen for Presets {
    fn title(&self) -> String {
        format!("preset · {}", fname(&ps(&self.model)))
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::Enter, tr!("enter", "invio"), tr!("use and edit", "usa e modifica")),
            (KeyCode::Char('a'), "a", tr!("start", "avvia")),
            (KeyCode::Char('n'), "n", tr!("new", "nuovo")),
            (KeyCode::Char('d'), "d", tr!("copy", "duplica")),
            (KeyCode::Char('r'), "r", tr!("rename", "rinomina")),
            (KeyCode::Char('x'), "x", tr!("delete", "elimina")),
            (KeyCode::Char('e'), "e", tr!("export", "esporta")),
            (KeyCode::Char('i'), "i", tr!("import", "importa")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        self.names = preset::preset_names(&ctx.state, &self.model);
        let sel = preset::preset_name(&ctx.state, &self.model);
        self.list.mark = self.names.iter().position(|n| *n == sel);
        let [info, table] = Layout::vertical([Constraint::Length(2), Constraint::Fill(1)]).areas(area);
        let hint = tr!(
            "● = the one enter/start and `corral -y` use; the values shown are the ones that differ from the default",
            "● = quello usato da invio/avvia e da `corral -y`; i valori mostrati sono quelli diversi dal default"
        );
        f.render_widget(Paragraph::new(sp(hint, st(DIM))), info);
        let rows = self
            .names
            .iter()
            .map(|n| {
                let s = models::summary(&self.values(ctx, n));
                vec![
                    sp(n.clone(), bold(FG)),
                    sp(if s.is_empty() { tr!("(all default)", "(tutto default)").into() } else { s }, st(DIM)),
                ]
            })
            .collect();
        self.list.draw(f, table, &[tr!("name", "nome"), tr!("changed values", "valori cambiati")], rows, ctx);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if let Ev::Answer(config::ALREADY, Answer::Pick(i)) = ev {
            let p = preset::get_preset(&ctx.state, &self.model);
            return config::on_already(ctx, *i, &self.model, &p);
        }
        if let Ev::Answer(tag, a) = ev {
            self.answer(tag, a, ctx);
            return Act::None;
        }
        if let Some(Hit::Open(_)) = self.list.on(ev) {
            self.select(ctx);
            return Act::Push(Box::new(config::Config::new(ctx, &self.model, None)));
        }
        let cur = self.name();
        match key(ev) {
            Some(KeyCode::Char('a')) => {
                self.select(ctx);
                let p = preset::get_preset(&ctx.state, &self.model);
                return config::start(ctx, &self.model, &p);
            }
            Some(KeyCode::Char('n')) => {
                let hint = tr!("a name, e.g. \"coding 32k\"", "nome, es. \"coding 32k\"");
                ctx.ask("new", Modal::prompt(tr!("new preset", "nuovo preset"), hint, ""))
            }
            Some(KeyCode::Char('d')) => {
                let def = models::unique(&trf!("{cur} copy", "{cur} copia"), &self.names);
                let title = trf!("copy \"{cur}\"", "duplica \"{cur}\"");
                ctx.ask("dup", Modal::prompt(&title, tr!("the copy's name", "nome della copia"), &def));
            }
            Some(KeyCode::Char('r')) => ctx.ask(
                "rename",
                Modal::prompt(&trf!("rename \"{cur}\"", "rinomina \"{cur}\""), tr!("new name", "nuovo nome"), &cur),
            ),
            Some(KeyCode::Char('x')) => ctx.ask(
                "delete",
                Modal::ask(&trf!("delete the preset \"{cur}\"?", "elimino il preset \"{cur}\"?"), false),
            ),
            Some(KeyCode::Char('e')) => {
                let def = ps(&models::export_path(&self.model, &cur));
                ctx.ask(
                    "export",
                    Modal::prompt(&trf!("export \"{cur}\"", "esporta \"{cur}\""), tr!("JSON file", "file JSON"), &def),
                );
            }
            Some(KeyCode::Char('i')) => ctx.ask(
                "import",
                Modal::prompt(
                    tr!("import a preset", "importa preset"),
                    tr!(
                        "a JSON file exported by Corral (or {key: value})",
                        "file JSON esportato da Corral (o {chiave: valore})"
                    ),
                    "~/",
                ),
            ),
            _ => return Act::Pass,
        }
        Act::None
    }
}
