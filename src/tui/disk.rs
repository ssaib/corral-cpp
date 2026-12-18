//! Disk space taken by the models (from the models screen, D): space per source, the same file
//! kept in several places (joined with a hard link where both sit on one disk, else one deleted),
//! models not started for a while. Every destructive action asks first, and is refused while a
//! server running here uses the file (`models::Guard`).

use std::fs;
use std::path::{Path, PathBuf};

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::models::{Guard, model_users};
use super::widgets::*;
use super::{Act, Answer, Ctx, Ev, Key, Screen, Task, answer};
use crate::common::*;
use crate::models::disk::{self, Usage};
use crate::models::{self, Local};
use crate::preset::RE_SPLIT;

/// One file of a group of copies.
struct Copy {
    path: PathBuf,
    source: &'static str,
    size: u64,
    /// on the same disk as the group's first copy: a hard link can join them
    linkable: bool,
    /// a link (the HF cache's snapshots point at its blobs): deleting it frees nothing
    symlink: bool,
    /// in a folder of Corral's or of the user's: another app's (a cache, LM Studio) is only read
    managed: bool,
}

/// What the background scan found.
struct Report {
    usage: Vec<Usage>,
    /// per source, its folders
    folders: Vec<(&'static str, Vec<PathBuf>)>,
    /// groups of copies, the one to keep first (Corral's own when there is one)
    dups: Vec<Vec<Copy>>,
    models: Vec<Local>,
    /// free space on the disk of Corral's models folder
    free: Option<u64>,
}

fn scan(state: &State) -> Report {
    let sources = models::sources(state);
    let files = disk::gguf_files(&sources);
    let source_of = |p: &Path| files.iter().find(|f| f.1 == p).map_or("?", |f| f.0);
    let managed = |p: &Path| sources.iter().any(|(_, dir, mine)| *mine && p.starts_with(dir));
    let paths: Vec<PathBuf> = files.iter().map(|f| f.1.clone()).collect();
    let dups = disk::duplicates(&paths)
        .into_iter()
        .map(|group| {
            let volume = |p: &Path| fs::canonicalize(p).ok().and_then(|c| file_id(&c)).map(|id| id.0);
            let first = volume(&group[0]);
            group
                .iter()
                .map(|p| Copy {
                    source: source_of(p),
                    size: fs::metadata(p).map_or(0, |m| m.len()),
                    linkable: first.is_some() && volume(p) == first,
                    symlink: fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()),
                    managed: managed(p),
                    path: p.clone(),
                })
                .collect()
        })
        .collect();
    let mut folders: Vec<(&'static str, Vec<PathBuf>)> = vec![];
    for (label, dir, _) in &sources {
        match folders.iter_mut().find(|f| f.0 == *label) {
            Some(f) => f.1.push(dir.clone()),
            None => folders.push((label, vec![dir.clone()])),
        }
    }
    Report {
        usage: disk::usage(&sources),
        folders,
        dups,
        models: models::scan_sources(&sources),
        free: disk_free(&crate::hub::models_dir()),
    }
}

/// What deleting `model` makes Corral forget about it (its presets, star, tags), when there is any.
fn forgotten(ctx: &Ctx, model: &Path) -> Option<Line<'static>> {
    let key = ps(model);
    let mut what = vec![];
    if let Some(named) = ctx.state.presets.get(&key) {
        let names: Vec<&str> = named.keys().map(String::as_str).collect();
        what.push(trf!("its presets ({})", "i suoi preset ({})", names.join(", ")));
    }
    if ctx.state.favorites.contains(&key) {
        what.push(tr!("its star", "la stella").to_string());
    }
    if let Some(tags) = ctx.state.tags.get(&key).filter(|t| !t.is_empty()) {
        let tags: Vec<String> = tags.iter().map(|t| format!("#{t}")).collect();
        what.push(trf!("its tags ({})", "le etichette ({})", tags.join(" ")));
    }
    if what.is_empty() {
        return None;
    }
    let msg = trf!("and Corral forgets {}", "e Corral dimentica {}", what.join(", "));
    Some(Line::from(sp(msg, st(WARN))))
}

/// The copies of a report, one row each: (group, index in the group).
fn rows_of(r: &Report) -> Vec<(usize, usize)> {
    r.dups.iter().enumerate().flat_map(|(g, v)| (0..v.len()).map(move |k| (g, k))).collect()
}

/// What the pending question (or the guard) is about.
#[derive(Clone)]
enum Target {
    /// replace the second with a hard link to the first
    Link(PathBuf, PathBuf),
    /// delete these files of a model
    Delete(PathBuf, Vec<PathBuf>),
}

const TABS: [[&str; 2]; 3] =
    [["space per source", "spazio per sorgente"], ["copies", "copie"], ["unused", "non usati"]];

pub struct Disk {
    tab: usize,
    tabs: Zones<usize>,
    list: List,
    load: Option<Task<Report>>,
    report: Option<Report>,
    /// "unused" = not started from Corral for this many days
    days: u64,
    /// a hard link being made (both files are read in full first)
    job: Option<Task<Result<u64, String>>>,
    target: Option<Target>,
    guard: Guard,
}

impl Disk {
    pub fn new(ctx: &Ctx) -> Self {
        let mut s = Self {
            tab: 0,
            tabs: Zones::default(),
            list: List::new(0),
            load: None,
            report: None,
            days: 30,
            job: None,
            target: None,
            guard: Guard::default(),
        };
        s.reload(ctx);
        s
    }

    fn reload(&mut self, ctx: &Ctx) {
        let state = ctx.state.clone();
        self.load = Some(Task::once(move || scan(&state)));
    }

    /// The copies, one row each: (group, index in the group).
    fn copy_rows(&self) -> Vec<(usize, usize)> {
        self.report.as_ref().map_or(vec![], rows_of)
    }

    fn unused(&self, ctx: &Ctx) -> Vec<(PathBuf, Option<u64>)> {
        let Some(r) = &self.report else { return vec![] };
        disk::unused(&ctx.state, &r.models, self.days, unix_now())
    }

    fn local(&self, p: &Path) -> Option<&Local> {
        self.report.as_ref()?.models.iter().find(|m| m.path == p)
    }

    fn set_tab(&mut self, tab: usize) {
        self.tab = tab;
        self.list = List::new(0);
    }

    /// Join the selected copy to the group's first with a hard link.
    fn ask_link(&mut self, ctx: &mut Ctx) {
        let Some((g, k)) = self.copy_rows().get(self.list.sel).copied() else { return };
        let Some(r) = &self.report else { return };
        let (keep, dup) = (&r.dups[g][0], &r.dups[g][k]);
        if k == 0 {
            return ctx.toast(
                tr!(
                    "this is the copy the others get linked to: pick one of the others",
                    "questa è la copia a cui si collegano le altre: scegline un'altra"
                ),
                WARN,
            );
        }
        if !dup.linkable {
            return ctx.toast(
                tr!(
                    "on another disk: a hard link can't join them, delete one (x)",
                    "su un altro disco: un hard link non può unirle, cancellane una (x)"
                ),
                WARN,
            );
        }
        self.confirm(ctx, Target::Link(keep.path.clone(), dup.path.clone()));
    }

    /// Delete the selected row's file(s): a copy, or an unused model.
    fn ask_delete(&mut self, ctx: &mut Ctx) {
        let target = match self.tab {
            1 => {
                let Some((g, k)) = self.copy_rows().get(self.list.sel).copied() else { return };
                let Some(r) = &self.report else { return };
                let c = &r.dups[g][k];
                if k == 0 {
                    return ctx.toast(
                        tr!(
                            "this is the copy that stays: delete one of the others",
                            "questa è la copia che resta: elimina una delle altre"
                        ),
                        WARN,
                    );
                }
                if !c.managed {
                    let source = c.source;
                    return ctx.toast(
                        trf!(
                            "{source} manages it: delete it there, or link it (l)",
                            "lo gestisce {source}: cancellalo da lì, o collegalo (l)"
                        ),
                        WARN,
                    );
                }
                if c.symlink {
                    return ctx.toast(
                        tr!(
                            "a link of a cache: deleting it frees nothing (link the copies, or clean the cache with its tool)",
                            "un link di una cache: cancellarlo non libera nulla (collega le copie, o pulisci la cache col suo strumento)"
                        ),
                        WARN,
                    );
                }
                if RE_SPLIT.is_match(fname(&ps(&c.path))) {
                    return ctx.toast(
                        tr!(
                            "a part of a split model: deleting it would break that model (link it instead)",
                            "una parte di un modello diviso: cancellarla romperebbe il modello (collegala invece)"
                        ),
                        WARN,
                    );
                }
                Target::Delete(c.path.clone(), vec![c.path.clone()])
            }
            2 => {
                let Some((p, _)) = self.unused(ctx).get(self.list.sel).cloned() else { return };
                let Some(m) = self.local(&p) else { return };
                if !m.managed {
                    let source = m.source;
                    return ctx.toast(
                        trf!(
                            "{source} manages it: delete it there (here I only read it)",
                            "lo gestisce {source}: cancellalo da lì (qui lo leggo soltanto)"
                        ),
                        WARN,
                    );
                }
                let found = self.report.as_ref().map_or(&[][..], |r| &r.models[..]);
                let plan = models::delete_plan(&ctx.state, &p, found);
                Target::Delete(p, plan)
            }
            _ => return,
        };
        self.confirm(ctx, target);
    }

    /// The in-use guard, then the question.
    fn confirm(&mut self, ctx: &mut Ctx, t: Target) {
        let (subject, then) = match &t {
            Target::Link(_, dup) => (dup.clone(), "link"),
            Target::Delete(m, _) => (m.clone(), "delete"),
        };
        self.target = Some(t.clone());
        if !self.guard.free(ctx, fname(&ps(&subject)), model_users(ctx, &subject), then) {
            return;
        }
        let bytes = |p: &Path| fs::metadata(p).map_or(0, |m| m.len());
        match t {
            Target::Link(keep, dup) => {
                let body = vec![
                    Line::from(vec![sp(tr!("keep  ", "tengo  "), st(DIM)), sp(short(&ps(&keep)), bold(FG))]),
                    Line::from(vec![sp(tr!("link  ", "lego   "), st(DIM)), sp(short(&ps(&dup)), bold(FG))]),
                    Line::default(),
                    Line::from(sp(
                        trf!(
                            "both stay where they are, as one file: frees {}. First I read both in full to be sure \
                             they're the same. Go on?",
                            "restano entrambi dove sono, come un unico file: libera {}. Prima li leggo per intero per \
                             essere sicuro che siano uguali. Procedo?",
                            size(bytes(&dup))
                        ),
                        st(FG),
                    )),
                ];
                ctx.ask("link", Modal::confirm(tr!("join the copies", "unisci le copie"), body, true));
            }
            Target::Delete(_, plan) => {
                let total: u64 = plan.iter().map(|f| bytes(f)).sum();
                let mut body: Vec<Line<'static>> =
                    plan.iter().map(|f| Line::from(cell(format!("  {}", short(&ps(f)))))).collect();
                body.push(Line::default());
                if let Some(l) = forgotten(ctx, &subject) {
                    body.push(l);
                }
                body.push(Line::from(sp(
                    trf!(
                        "frees {} · it can't be undone. Delete it?",
                        "libera {} · non si può annullare. Elimino?",
                        size(total)
                    ),
                    st(FG),
                )));
                ctx.ask("delete", Modal::confirm(tr!("delete", "elimina"), body, false));
            }
        }
    }

    fn answer(&mut self, tag: &str, a: &Answer, ctx: &mut Ctx) {
        match (tag, a, self.target.clone()) {
            ("link", Answer::Yes, Some(Target::Link(keep, dup))) => {
                self.job = Some(Task::once(move || disk::dedup(&keep, &dup)));
            }
            ("delete", Answer::Yes, Some(Target::Delete(m, plan))) => {
                match models::delete(&mut ctx.state, &m, &plan) {
                    Ok(()) => ctx.toast(trf!("deleted {}", "eliminato {}", fname(&ps(&m))), OK),
                    Err(e) => ctx.error(e),
                }
                self.reload(ctx);
            }
            ("days", Answer::Text(t), _) => match t.trim().parse::<u64>() {
                Ok(d) => {
                    self.days = d;
                    self.list = List::new(0);
                }
                Err(_) if t.trim().is_empty() => {}
                Err(_) => ctx.error(trf!("«{t}» is not a number of days", "«{t}» non è un numero di giorni")),
            },
            _ => {}
        }
        if tag != "days" {
            self.target = None;
        }
    }

    fn draw_usage(&mut self, f: &mut Frame, area: Rect, r: &Report, ctx: &Ctx) {
        let rows = r
            .usage
            .iter()
            .map(|u| {
                let dirs = r.folders.iter().find(|x| x.0 == u.source).map_or(vec![], |x| x.1.clone());
                let dirs: Vec<String> = dirs.iter().map(|d| short(&ps(d))).collect();
                let color = if u.bytes == 0 { DIM } else { FG };
                vec![
                    sp(u.source, bold(color)),
                    cell(u.files.to_string()),
                    sp(size(u.bytes), st(color)),
                    sp(dirs.join(" · "), st(DIM)),
                ]
            })
            .collect();
        let head =
            [tr!("source", "sorgente"), tr!("files", "file"), tr!("space", "spazio"), tr!("folders", "cartelle")];
        self.list.draw(f, area, &head, rows, ctx);
    }

    fn draw_copies(&mut self, f: &mut Frame, area: Rect, r: &Report, ctx: &Ctx) {
        if r.dups.is_empty() {
            let msg = tr!("no file is kept twice", "nessun file è tenuto due volte");
            return f.render_widget(Paragraph::new(sp(msg, st(OK))), area);
        }
        let rows = rows_of(r)
            .iter()
            .map(|&(g, k)| {
                let c = &r.dups[g][k];
                let what = match k {
                    0 => sp(tr!("kept", "tenuta"), st(OK)),
                    _ if c.linkable && c.managed => sp(tr!("l link · x delete", "l lega · x elimina"), st(WARN)),
                    _ if c.linkable => sp(tr!("l link", "l lega"), st(WARN)),
                    _ if c.managed => sp(tr!("other disk: x delete", "altro disco: x elimina"), st(WARN)),
                    _ => sp(tr!("other disk", "altro disco"), st(DIM)),
                };
                let dir = c.path.parent().map_or(String::new(), |d| short(&ps(d)));
                vec![
                    sp(format!("{}", g + 1), st(if k == 0 { SIDE } else { FAINT })),
                    sp(fname(&ps(&c.path)).to_string(), if k == 0 { bold(FG) } else { st(FG) }),
                    sp(c.source, st(SIDE)),
                    sp(dir, st(DIM)),
                    cell(size(c.size)),
                    what,
                ]
            })
            .collect();
        let head = [
            tr!("group", "gruppo"),
            "file",
            tr!("source", "sorgente"),
            tr!("folder", "cartella"),
            tr!("size", "dimensione"),
            "",
        ];
        self.list.draw(f, area, &head, rows, ctx);
    }

    fn draw_unused(&mut self, f: &mut Frame, area: Rect, r: &Report, ctx: &Ctx) {
        let old = disk::unused(&ctx.state, &r.models, self.days, unix_now());
        if old.is_empty() {
            let msg = trf!(
                "every model was started in the last {} days",
                "ogni modello è stato avviato negli ultimi {} giorni",
                self.days
            );
            return f.render_widget(Paragraph::new(sp(msg, st(OK))), area);
        }
        let rows = old
            .iter()
            .map(|(p, days)| {
                let m = r.models.iter().find(|m| m.path == *p);
                let when = match days {
                    Some(d) => trf!("{d} days ago", "{d} giorni fa"),
                    None => tr!("never from Corral", "mai da Corral").into(),
                };
                vec![
                    sp(fname(&ps(p)).to_string(), bold(FG)),
                    sp(when, st(WARN)),
                    sp(m.map_or("", |m| m.source), st(if m.is_some_and(|m| m.managed) { SIDE } else { CYAN })),
                    sp(m.map_or(String::new(), |m| m.folder.clone()), st(DIM)),
                    cell(size(m.map_or(0, |m| m.size))),
                ]
            })
            .collect();
        let head = [
            tr!("model", "modello"),
            tr!("last start", "ultimo avvio"),
            tr!("source", "sorgente"),
            tr!("folder", "cartella"),
            tr!("size", "dimensione"),
        ];
        self.list.draw(f, area, &head, rows, ctx);
    }
}

impl Screen for Disk {
    fn title(&self) -> String {
        tr!("disk", "disco").into()
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        let mut k = vec![(KeyCode::Tab, "tab", tr!("view", "vista"))];
        match self.tab {
            1 => k.extend([
                (KeyCode::Char('l'), "l", tr!("hard link", "hard link")),
                (KeyCode::Char('x'), "x", tr!("delete", "elimina")),
            ]),
            2 => k.extend([
                (KeyCode::Char('x'), "x", tr!("delete", "elimina")),
                (KeyCode::Char('g'), "g", tr!("days", "giorni")),
            ]),
            _ => {}
        }
        k.extend([
            (KeyCode::Char('r'), "r", tr!("refresh", "aggiorna")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]);
        k
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let [tabs, info, body] =
            Layout::vertical([Constraint::Length(2), Constraint::Length(2), Constraint::Fill(1)]).areas(area);
        let labels: Vec<String> = TABS.iter().map(|t| crate::lang::pick(*t).to_string()).collect();
        let items: Vec<(&str, bool)> = labels.iter().enumerate().map(|(i, l)| (l.as_str(), i == self.tab)).collect();
        self.tabs.clear();
        for (i, r) in buttons(f, tabs, &items, SIDE, ctx).into_iter().enumerate() {
            self.tabs.add(r, i);
        }
        let Some(r) = self.report.take() else {
            let msg = trf!("{} reading the folders and the caches…", "{} leggo le cartelle e le cache…", spinner());
            f.render_widget(Paragraph::new(sp(msg, st(LOAD))), info);
            return;
        };
        let total: u64 = r.usage.iter().map(|u| u.bytes).sum();
        let mut line = vec![sp(trf!("{} of GGUF files", "{} di file GGUF", size(total)), st(FG))];
        if let Some(free) = r.free {
            line.push(sp(
                trf!(" · {} free on the disk of models/", " · {} liberi sul disco di models/", size(free)),
                st(DIM),
            ));
        }
        match self.tab {
            1 => {
                let spare: u64 =
                    r.dups.iter().flat_map(|g| g.iter().skip(1)).filter(|c| !c.symlink).map(|c| c.size).sum();
                line.push(sp(
                    trf!(
                        " · the copies take {} more than needed",
                        " · le copie occupano {} più del necessario",
                        size(spare)
                    ),
                    st(if spare > 0 { WARN } else { DIM }),
                ));
            }
            2 => line.push(sp(
                trf!(
                    " · not started from Corral for {} days (g changes it)",
                    " · non avviati da Corral da {} giorni (g per cambiare)",
                    self.days
                ),
                st(DIM),
            )),
            _ => {}
        }
        let mut lines = vec![Line::from(line)];
        if self.load.is_some() || self.job.is_some() {
            let what = if self.job.is_some() {
                tr!(
                    "comparing the two files byte by byte, then linking…",
                    "confronto i due file byte per byte, poi li lego…"
                )
            } else {
                tr!("reading again…", "rileggo…")
            };
            lines.push(Line::from(sp(format!("{} {what}", spinner()), st(LOAD))));
        }
        f.render_widget(Paragraph::new(lines), info);
        match self.tab {
            1 => self.draw_copies(f, body, &r, ctx),
            2 => self.draw_unused(f, body, &r, ctx),
            _ => self.draw_usage(f, body, &r, ctx),
        }
        self.report = Some(r);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if self.guard.on(ev, ctx) {
            return Act::None;
        }
        if let Ev::Answer(tag, a) = ev {
            self.answer(tag, a, ctx);
            return Act::None;
        }
        if let Some(p) = click(ev)
            && let Some(i) = self.tabs.at(p)
        {
            self.set_tab(i);
            return Act::None;
        }
        if self.list.on(ev).is_some() {
            return Act::None;
        }
        let busy = self.job.is_some() || self.report.is_none();
        match key(ev) {
            Some(KeyCode::Tab) => self.set_tab((self.tab + 1) % TABS.len()),
            Some(KeyCode::BackTab) => self.set_tab((self.tab + TABS.len() - 1) % TABS.len()),
            Some(KeyCode::Char('r')) if self.load.is_none() => self.reload(ctx),
            Some(KeyCode::Char('l')) if self.tab == 1 && !busy => self.ask_link(ctx),
            Some(KeyCode::Char('x')) if !busy => self.ask_delete(ctx),
            Some(KeyCode::Char('g')) if self.tab == 2 => ctx.ask(
                "days",
                Modal::prompt(
                    tr!("unused for how many days", "non usati da quanti giorni"),
                    tr!(
                        "models not started from Corral for at least this long",
                        "i modelli non avviati da Corral da almeno tanto"
                    ),
                    &self.days.to_string(),
                ),
            ),
            Some(KeyCode::Char('l' | 'x' | 'r')) => {}
            _ => return Act::Pass,
        }
        Act::None
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if let Some(r) = answer(&mut self.load) {
            self.report = Some(r);
        }
        if self.guard.ready(ctx).is_some()
            && let Some(t) = self.target.clone()
        {
            self.confirm(ctx, t);
        }
        if let Some(r) = answer(&mut self.job) {
            match r {
                Ok(freed) => ctx.toast(disk::linked_message(freed), OK),
                Err(e) => ctx.error(e),
            }
            self.reload(ctx);
        }
        Act::None
    }

    fn resume(&mut self, ctx: &mut Ctx) {
        self.reload(ctx);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyCode;

    use super::*;
    use crate::dashboard::Info;
    use crate::tui::models::kit::{Kit, sleeper};
    use crate::tui::tests::ctx;

    /// A file of the test's own under models/: `tag` makes its bytes unlike any other test's.
    fn file(dir: &str, name: &str, tag: &str) -> PathBuf {
        let p = crate::hub::models_dir().join(dir).join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        let bytes: Vec<u8> = tag.bytes().cycle().take(64 * 1024).collect();
        fs::write(&p, bytes).unwrap();
        p
    }

    fn disk(ctx: Ctx) -> Kit {
        let d = Disk::new(&ctx);
        let mut k = Kit::new(Box::new(d), ctx);
        k.tick_until(|k| k.draw().contains("di file GGUF"));
        k
    }

    #[test]
    fn space_per_source_and_copies_joined_with_a_hard_link() {
        let keep = file("test__W8DiskA", "W8Disk-Q4_0.gguf", "w8-disk-copies");
        let dup = file("test__W8DiskB", "W8Disk-Q4_0.gguf", "w8-disk-copies");
        let mut k = disk(ctx());
        assert_eq!(k.title(), "disco");
        let s = k.draw();
        assert!(s.contains("spazio per sorgente") && s.contains("corral") && s.contains("liberi sul disco"), "{s}");
        k.key(KeyCode::Tab);
        assert!(k.draw().contains("più del necessario"));
        k.select("test__W8DiskB").key(KeyCode::Char('l'));
        let s = k.draw();
        assert!(k.modal_open() && s.contains("unisci le copie") && s.contains("test__W8DiskA"), "{s}");
        k.key(KeyCode::Char('s'));
        k.tick_until(|k| k.toasted("legate"));
        // the model layer's words (on Unix: freed once the programs using the old copy close it)
        assert!(k.toasted(&disk::linked_message(64 * 1024)), "{:?}", k.toasts());
        assert_eq!(file_id(&keep), file_id(&dup), "{:?}", k.toasts());
        assert_eq!(fs::read(&dup).unwrap().len(), 64 * 1024);
        // the kept copy itself can't be linked to itself
        k.tick_until(|k| k.app.ctx.modal.is_none() && !k.draw().contains("rileggo"));
        let _ = fs::remove_dir_all(keep.parent().unwrap());
        let _ = fs::remove_dir_all(dup.parent().unwrap());
    }

    #[test]
    fn a_copy_in_use_is_not_deleted_until_its_server_stops() {
        let keep = file("test__W8DiskC", "W8Busy-Q4_0.gguf", "w8-disk-busy");
        let busy = file("test__W8DiskD", "W8Busy-Q4_0.gguf", "w8-disk-busy");
        let mut c = ctx();
        c.servers.push(sleeper(Info { alias: "w8-busy".into(), model: ps(&busy), ..Info::default() }));
        let mut k = disk(c);
        k.key(KeyCode::Tab);
        k.select("test__W8DiskD").key(KeyCode::Char('x'));
        assert!(k.draw().contains("è in uso"), "{}", k.draw());
        k.key(KeyCode::Char('n'));
        assert!(busy.exists() && !k.modal_open());
        k.key(KeyCode::Char('x')).key(KeyCode::Char('s')); // this time: stop it
        k.tick_until(|k| k.modal_open() && k.draw().contains("non si può annullare"));
        k.key(KeyCode::Char('s'));
        assert!(!busy.exists() && keep.exists(), "{:?}", k.toasts());
        let _ = fs::remove_dir_all(keep.parent().unwrap());
        let _ = fs::remove_dir_all(busy.parent().unwrap());
    }

    #[test]
    fn models_not_used_for_a_while() {
        let old = file("test__W8Unused", "W8Unused-Q4_0.gguf", "w8-disk-unused");
        let mut k = disk(ctx());
        k.key(KeyCode::Tab).key(KeyCode::Tab);
        let s = k.draw();
        assert!(s.contains("non avviati da Corral da 30 giorni") && s.contains("mai da Corral"), "{s}");
        k.key(KeyCode::Char('g')).ctrl('u').typed("molti").key(KeyCode::Enter);
        assert!(k.toasted("non è un numero"), "{:?}", k.toasts());
        k.key(KeyCode::Char('g')).ctrl('u').typed("7").key(KeyCode::Enter);
        assert!(k.draw().contains("da 7 giorni"));
        k.select("W8Unused-Q4_0").key(KeyCode::Char('x'));
        assert!(k.draw().contains("non si può annullare"));
        k.key(KeyCode::Char('s'));
        assert!(!old.exists() && k.toasted("eliminato W8Unused"), "{:?}", k.toasts());
        k.tick_until(|k| !k.draw().contains("W8Unused-Q4_0"));
        let _ = fs::remove_dir_all(old.parent().unwrap());
    }

    /// R4-7: the copy that stays and the copies in other apps' folders are not deleted here; a
    /// delete says what Corral forgets of the file (its presets, star, tags).
    #[test]
    fn copies_kept_or_of_other_apps_are_not_deleted() {
        let keep = file("test__R4DiskA", "R4Disk-Q4_0.gguf", "r4-disk-kept");
        let other = crate::common::home().join(".lmstudio").join("models").join("r4").join("R4Disk-Q4_0.gguf");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::copy(&keep, &other).unwrap();
        let mine = file("test__R4DiskB", "R4Disk-Q4_0.gguf", "r4-disk-kept");
        let mut c = ctx();
        let mut p = crate::preset::get_preset(&c.state, &mine);
        p.insert("ctx".into(), "4096".into());
        crate::preset::put_preset(&mut c.state, &mine, &p).unwrap();
        c.state.favorites.push(ps(&mine));
        let mut k = disk(c);
        k.key(KeyCode::Tab);
        k.select("test__R4DiskA").key(KeyCode::Char('x'));
        assert!(!k.modal_open() && k.toasted("la copia che resta"), "{:?}\n{}", k.toasts(), k.draw());
        k.select("LM Studio").key(KeyCode::Char('x'));
        assert!(!k.modal_open() && k.toasted("lo gestisce LM Studio"), "{:?}\n{}", k.toasts(), k.draw());
        assert!(keep.exists() && other.exists());
        k.select("test__R4DiskB").key(KeyCode::Char('x'));
        let s = k.draw();
        assert!(s.contains("e Corral dimentica i suoi preset (default), la stella"), "{s}");
        k.key(KeyCode::Char('n'));
        assert!(mine.exists());
        let _ = fs::remove_dir_all(keep.parent().unwrap());
        let _ = fs::remove_dir_all(mine.parent().unwrap());
        let _ = fs::remove_dir_all(other.parent().unwrap());
    }
}
