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

/// The model checked, and what Hugging Face says of it.
type Checked = (PathBuf, Result<(String, Update), String>);
/// The models found, and whether each has an mmproj next to it.
type Found = (Vec<Local>, Vec<bool>);

// -- in use: the servers running here that hold a file (B14) ----------------------------------------

/// The command lines of this computer's running servers, program first, as `installs::in_use` and
/// `models::in_use_with` read them: (server id, its name, command).
/// A single server's is the one it was started with; a router's names its INI only, so its models
/// come from the profile, as does the whole command of a server adopted from an old run file.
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
    if !info.router
        && let Some(cmd) = s.command()
    {
        return cmd.to_vec();
    }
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
    plan: Vec<PathBuf>,        // files the pending delete removes
    target: Option<PathBuf>,   // the model of the pending delete
    updating: Option<PathBuf>, // the model of the pending update (the one checked)
    tagging: Option<PathBuf>,  // the model whose tags are being typed
    repo: String,              // repo of the pending update
    dir: usize,                // extra folder pending removal
    filter: String,            // `/`: words to look for in name, folder, quant, tags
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
            updating: None,
            tagging: None,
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
        let Some(m) = self.updating.clone() else { return Act::None };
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
                if let Some(m) = self.tagging.take() {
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
        self.tagging = Some(m);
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
        let tagged = view.iter().any(|&i| !models::tags_of(&ctx.state, &self.rows[i].path).is_empty());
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
                let name = fname(&key).to_string();
                let mut row = vec![if models::is_favorite(&ctx.state, &r.path) {
                    sp(format!("★ {name}"), bold(WARN))
                } else {
                    sp(name, bold(FG))
                }];
                if tagged {
                    let tags: Vec<String> =
                        models::tags_of(&ctx.state, &r.path).iter().map(|t| format!("#{t}")).collect();
                    row.push(sp(tags.join(" "), st(CYAN)));
                }
                row.extend([
                    sp(up, bold(OK)),
                    sp(r.source, st(if r.managed { SIDE } else { CYAN })),
                    sp(r.folder.clone(), st(DIM)),
                    cell(size(r.size)),
                    cell(used),
                    cell(pre),
                    tick(v),
                ]);
                row
            })
            .collect();
        // the tags' column only when some model shown has tags: the names keep their room
        let mut head = vec![tr!("model", "modello")];
        if tagged {
            head.push(tr!("tags", "etichette"));
        }
        head.extend([
            tr!("running", "attivo"),
            tr!("source", "sorgente"),
            tr!("folder", "cartella"),
            tr!("size", "dimensione"),
            tr!("last used", "ultimo uso"),
            "preset",
            "vision",
        ]);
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
                        self.check = Some(Task::once(move || (p.clone(), models::check_update(&p))));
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
            && let Some((checked, r)) = t.poll().pop()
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
                    self.updating = Some(checked);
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

/// A screen in the loop's whole chrome (header, footer, modals, toasts), drawn into a TestBackend,
/// with the context at hand: the screens of this wave test themselves with it (`tui::tests::Harness`
/// keeps its context to itself).
#[cfg(test)]
pub(crate) mod kit {
    use std::thread;
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    use std::path::Path;

    use crate::common::ps;
    use crate::dashboard::Info;
    use crate::server::{Launch, Server};
    use crate::tui::{App, Ctx, Screen};

    pub struct Kit {
        pub(in crate::tui) app: App,
        _servers: crate::fake::SharedServers, // after `app`: dropped once its servers stopped
    }

    impl Kit {
        pub fn new(screen: Box<dyn Screen>, ctx: Ctx) -> Self {
            let servers = crate::fake::shared_servers();
            Self { app: App::new(vec![screen], ctx), _servers: servers }
        }

        pub fn ctx(&mut self) -> &mut Ctx {
            &mut self.app.ctx
        }

        pub fn draw(&mut self) -> String {
            let mut term = Terminal::new(TestBackend::new(140, 40)).unwrap();
            term.draw(|f| self.app.draw(f)).unwrap();
            let buf = term.backend().buffer();
            let mut out = String::new();
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    out.push_str(buf[(x, y)].symbol());
                }
                out.push('\n');
            }
            out
        }

        pub fn tick(&mut self) {
            self.app.ctx.pump();
            if let Some(top) = self.app.stack.last_mut() {
                let a = top.tick(&mut self.app.ctx);
                self.app.apply(a);
            }
            if !self.app.stack.is_empty() {
                self.draw();
            }
        }

        /// Ticks until `done`, at most ~15 s.
        pub fn tick_until(&mut self, mut done: impl FnMut(&mut Self) -> bool) {
            for _ in 0..1500 {
                if done(self) {
                    return;
                }
                self.tick();
                thread::sleep(Duration::from_millis(10));
            }
            let screen = self.draw();
            panic!("still waiting after 15 s\ntoasts: {:?}\n{screen}", self.toasts());
        }

        pub fn key(&mut self, code: KeyCode) -> &mut Self {
            self.app.event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
            self.draw();
            self
        }

        pub fn ctrl(&mut self, c: char) -> &mut Self {
            self.app.event(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)));
            self.draw();
            self
        }

        pub fn typed(&mut self, text: &str) -> &mut Self {
            for c in text.chars() {
                self.key(KeyCode::Char(c));
            }
            self
        }

        /// Move the selection (the row with ▌) to the row showing `text`.
        pub fn select(&mut self, text: &str) -> &mut Self {
            self.key(KeyCode::Home);
            for _ in 0..300 {
                if self.draw().lines().any(|l| l.contains('▌') && l.contains(text)) {
                    return self;
                }
                self.key(KeyCode::Down);
            }
            panic!("no row shows «{text}»:\n{}", self.draw());
        }

        pub fn toasts(&self) -> Vec<String> {
            self.app.ctx.toasts.iter().map(|t| t.msg.clone()).collect()
        }

        pub fn toasted(&self, text: &str) -> bool {
            self.toasts().iter().any(|t| t.contains(text))
        }

        pub fn modal_open(&self) -> bool {
            self.app.ctx.modal.is_some()
        }

        pub fn title(&self) -> String {
            self.app.stack.last().map(|s| s.title()).unwrap_or_default()
        }
    }

    /// A process that just waits, under a server's name: what the in-use guards look at is the
    /// dashboard's `info` (the model, the install), not the program.
    /// A server that only sleeps, started like one of `info.model`: its command line names the
    /// model as llama-server's would (`-m`), which is what the in-use guards read.
    pub fn sleeper(info: Info) -> Server {
        let args = if info.model.is_empty() { vec![] } else { vec!["-m".to_string(), info.model.clone()] };
        sleeper_with(info, &args)
    }

    /// A sleeper whose command line goes on with `args` (a llama-server's -m, -md…), which it ignores.
    pub fn sleeper_with(info: Info, args: &[String]) -> Server {
        sleeper_as(shell(), info, args)
    }

    /// A sleeper run from install folder `bin` as its llama-server (a copy of the shell there), as a
    /// server of that install is.
    pub fn sleeper_on(info: Info, bin: &Path) -> Server {
        std::fs::create_dir_all(bin).unwrap();
        let prog = bin.join(format!("llama-server{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(shell(), &prog).unwrap();
        sleeper_as(ps(&prog), info, &[])
    }

    fn shell() -> String {
        if cfg!(windows) { std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into()) } else { "/bin/sh".into() }
    }

    fn sleeper_as(prog: String, info: Info, args: &[String]) -> Server {
        let mut cmd: Vec<String> = if cfg!(windows) {
            // whatever Server::start appends (--metrics, --port) goes to rem
            vec![prog, "/c".into(), "ping -n 120 127.0.0.1 >nul & rem".into()]
        } else {
            vec![prog, "-c".into(), "exec sleep 120".into(), "sleeper".into()]
        };
        cmd.extend_from_slice(args);
        Server::start(&Launch { cmd, env: vec![], info, notes: vec![] }, vec![]).expect("the sleeper starts")
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ratatui::crossterm::event::KeyCode;

    use super::kit::{Kit, sleeper, sleeper_with};
    use super::*;
    use crate::dashboard::Info;
    use crate::tui::tests::ctx;

    /// A model file of the test's own under models/ (different bytes from every other test's).
    fn model(dir: &str, name: &str) -> PathBuf {
        let p = crate::hub::models_dir().join(dir).join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, format!("GGUF {dir}/{name}")).unwrap();
        p
    }

    fn models(ctx: crate::tui::Ctx, wait_for: &str) -> Kit {
        let m = Models::new(&ctx);
        let mut k = Kit::new(Box::new(m), ctx);
        k.tick_until(|k| k.draw().contains(wait_for));
        k
    }

    #[test]
    fn favorites_tags_and_the_filter() {
        let alpha = model("test__W8Fav", "W8Fav-Alpha-Q4_K_M.gguf");
        let _beta = model("test__W8Fav", "W8Fav-Beta-Q8_0.gguf");
        let gamma = model("test__W8Fav", "W8Fav-Gamma-Q4_K_M.gguf");
        let mut k = models(ctx(), "W8Fav-Gamma");
        // `/`: by name, folder, quant
        k.key(KeyCode::Char('/')).typed("w8fav q4_k_m").key(KeyCode::Enter);
        let s = k.draw();
        assert!(s.contains("W8Fav-Alpha") && s.contains("W8Fav-Gamma") && !s.contains("W8Fav-Beta"), "{s}");
        assert!(s.contains("2 mostrati"), "{s}");
        // a favorite goes first, and the selection follows it
        k.select("W8Fav-Gamma").key(KeyCode::Char('*'));
        assert!(k.toasted("preferito"), "{:?}", k.toasts());
        assert_eq!(k.ctx().state.favorites, [ps(&gamma)]);
        let s = k.draw();
        assert!(s.find("W8Fav-Gamma").unwrap() < s.find("W8Fav-Alpha").unwrap(), "{s}");
        assert!(s.lines().any(|l| l.contains('▌') && l.contains("★ W8Fav-Gamma")), "{s}");
        // tags, then found by the filter
        k.key(KeyCode::Char('t')).typed("lavoro, #test").key(KeyCode::Enter);
        assert_eq!(k.ctx().state.tags[&ps(&gamma)], ["lavoro", "test"]);
        assert!(k.draw().contains("#lavoro #test"));
        k.key(KeyCode::Char('/')).ctrl('u').typed("#lavoro").key(KeyCode::Enter);
        let s = k.draw();
        assert!(s.contains("W8Fav-Gamma") && !s.contains("W8Fav-Alpha"), "{s}");
        // esc clears the filter first, a second one goes back
        k.key(KeyCode::Esc);
        assert!(k.draw().contains("W8Fav-Beta"));
        k.key(KeyCode::Char('/')).typed("nothing-is-called-so").key(KeyCode::Enter);
        assert!(k.draw().contains("nessun modello per «nothing-is-called-so»"));
        k.key(KeyCode::Esc).select("W8Fav-Gamma").key(KeyCode::Char('*')); // the star again: off
        assert!(k.ctx().state.favorites.is_empty(), "{:?}", k.toasts());
        // the keys the footer has no room for are in the ? window
        k.key(KeyCode::Char('?'));
        assert!(k.draw().contains("preset orfani"));
        k.key(KeyCode::Esc).key(KeyCode::Char('q'));
        assert!(k.app.stack.is_empty());
        let _ = fs::remove_dir_all(alpha.parent().unwrap());
    }

    #[test]
    fn delete_refused_while_a_server_uses_the_model() {
        // before its sleeper starts: a test that adopts every server in run/ would stop it
        let _servers = crate::fake::shared_servers();
        let m = model("test__W8Guard", "W8Guard-Q4_0.gguf");
        let mut c = ctx();
        let info = Info { alias: "w8-guard".into(), model: ps(&m), ..Info::default() };
        c.servers.push(sleeper(info));
        let mut k = models(c, "W8Guard-Q4_0");
        k.select("W8Guard-Q4_0").key(KeyCode::Char('x'));
        let s = k.draw();
        assert!(s.contains("W8Guard-Q4_0.gguf è in uso") && s.contains("w8-guard"), "{s}");
        k.key(KeyCode::Char('s')); // stop it
        assert!(k.toasted("fermo 1 server"), "{:?}", k.toasts());
        // once it ended, the delete is asked again
        k.tick_until(|k| k.modal_open() && k.draw().contains("non si può annullare"));
        k.key(KeyCode::Char('s'));
        assert!(!m.exists(), "{:?}", k.toasts());
        let _ = fs::remove_dir_all(m.parent().unwrap());
    }

    #[test]
    fn the_running_commands_name_the_files_in_use() {
        // before its sleeper starts: a test that adopts every server in run/ would stop it
        let _servers = crate::fake::shared_servers();
        let m = model("test__W8Cmd", "W8Cmd-Q4_0.gguf");
        let draft = model("test__W8Cmd", "W8Cmd-draft-Q4_0.gguf");
        let mut c = ctx();
        let p = Preset::from([("draft".to_string(), ps(&draft))]);
        c.state.presets.entry(ps(&m)).or_default().insert("default".into(), p);
        let info = Info { alias: "w8-cmd".into(), model: ps(&m), install: "w8-none".into(), ..Info::default() };
        let args = ["-m".to_string(), ps(&m), "-md".to_string(), ps(&draft)];
        c.servers.push(sleeper_with(info, &args));
        let mut prof = crate::router::Profile::default();
        let entry = |id: &str, p: &Path| crate::router::Entry { id: id.into(), model: ps(p), ..Default::default() };
        prof.models.push(entry("only-here", &model("test__W8Cmd", "W8Cmd-routed-Q4_0.gguf")));
        c.state.routers.insert("w8-profile".into(), prof);
        let info = Info { alias: "w8-profile".into(), router: true, ..Info::default() };
        c.servers.push(sleeper(info));
        let names = |v: Vec<(u64, String)>| v.into_iter().map(|u| u.1).collect::<Vec<_>>();
        assert_eq!(names(model_users(&c, &m)), ["w8-cmd"]);
        assert_eq!(names(model_users(&c, &draft)), ["w8-cmd"], "a draft model in its preset");
        // what it was started with counts, not the preset as edited since
        c.state.presets.get_mut(&ps(&m)).unwrap().get_mut("default").unwrap().remove("draft");
        assert_eq!(names(model_users(&c, &draft)), ["w8-cmd"], "the running server still reads its draft");
        let routed = m.with_file_name("W8Cmd-routed-Q4_0.gguf");
        assert_eq!(names(model_users(&c, &routed)), ["w8-profile"], "a model of a running router");
        assert!(model_users(&c, &m.with_file_name("other.gguf")).is_empty());
        let _ = fs::remove_dir_all(m.parent().unwrap());
    }

    #[test]
    fn an_import_shows_what_it_sets_and_is_not_selected() {
        let m = model("test__W8Import", "W8Import-Q4_0.gguf");
        let dir = m.parent().unwrap().to_path_buf();
        let risky = dir.join("risky.preset.json");
        let values = r#"{"ctx": "8192", "extra": "--tools all", "host": "0.0.0.0", "mmproj": "/nonexistent/mm.gguf"}"#;
        fs::write(&risky, format!(r#"{{"corral_preset": 1, "name": "shared", "values": {values}}}"#)).unwrap();
        let plain = dir.join("plain.json");
        fs::write(&plain, r#"{"ctx": "4096"}"#).unwrap();
        let mut k = Kit::new(Box::new(Presets::new(&m)), ctx());
        k.draw();
        let import = |k: &mut Kit, f: &Path| {
            k.key(KeyCode::Char('i')).ctrl('u').typed(&ps(f)).key(KeyCode::Enter);
        };
        import(&mut k, &risky);
        let s = k.draw();
        assert!(k.modal_open(), "{s}");
        for shown in ["extra = --tools all", "host = 0.0.0.0", "non c'è su questo computer", "resta con «default»"] {
            assert!(s.contains(shown), "«{shown}» missing:\n{s}");
        }
        k.key(KeyCode::Char('n'));
        assert!(!preset::preset_names(&k.ctx().state, &m).contains(&"shared".to_string()), "refused: nothing saved");
        import(&mut k, &risky);
        k.key(KeyCode::Char('s'));
        let names = preset::preset_names(&k.ctx().state, &m);
        assert!(names.contains(&"shared".to_string()), "{names:?} {:?}", k.toasts());
        assert_eq!(preset::preset_name(&k.ctx().state, &m), "default", "an import is never selected by itself");
        let shared = preset::get_named(&k.ctx().state, &m, "shared");
        assert_eq!((shared["extra"].as_str(), shared["ctx"].as_str()), ("--tools all", "8192"));
        // nothing to show: in at once
        import(&mut k, &plain);
        assert!(!k.modal_open() && k.toasted("importato \"plain\""), "{:?}", k.toasts());
        let _ = fs::remove_dir_all(dir);
    }

    /// R4-8: an update check that ends after the tags of another model were asked (and given up):
    /// the update is about the model checked, and so is its in-use guard.
    #[test]
    fn an_update_check_stays_with_the_model_checked() {
        let _servers = crate::fake::shared_servers();
        let a = model("test__R4Upd", "R4Upd-A-Q4_0.gguf");
        let _b = model("test__R4Upd", "R4Upd-B-Q4_0.gguf");
        let mut c = ctx();
        c.servers.push(sleeper(Info { alias: "r4-upd".into(), model: ps(&a), ..Info::default() }));
        let mut m = Models::new(&c);
        // the check of A, answered when the test says so
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let checked = a.clone();
        m.check = Some(Task::once(move || {
            let _ = wait.recv();
            (checked, Ok(("test/R4Upd".to_string(), Update::Changed(vec!["R4Upd-A-Q4_0.gguf".into()]))))
        }));
        let mut k = Kit::new(Box::new(m), c);
        k.tick_until(|k| k.draw().contains("R4Upd-B"));
        k.select("R4Upd-B").key(KeyCode::Char('t'));
        assert!(k.modal_open());
        k.key(KeyCode::Esc); // tags of B: given up
        go.send(()).unwrap();
        k.tick_until(|k| k.modal_open());
        assert!(k.draw().contains("nuova versione su test/R4Upd"), "{}", k.draw());
        k.key(KeyCode::Char('s'));
        let s = k.draw();
        assert!(s.contains("R4Upd-A-Q4_0.gguf è in uso") && s.contains("r4-upd"), "the guard is A's: {s}");
        k.key(KeyCode::Char('n'));
        assert!(a.exists());
        let _ = fs::remove_dir_all(a.parent().unwrap());
    }
}
