//! Agent screens: the recipes (a role → model wizard that makes a multi-model profile) and the
//! export of a profile's client configs, with a test of each of its models.

use std::fs;
use std::path::PathBuf;

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};

use super::router::{Editor, running};
use super::widgets::*;
use super::{Act, Answer, Ctx, Ev, Key, Screen, Task};
use crate::agent::{self, FORMATS, RECIPES, Recipe};
use crate::common::*;
use crate::lang::pick;
use crate::server::Server;
use crate::tui::dashboard::copy;
use crate::{preset, router};

/// The role → model choice in progress.
struct Wizard {
    recipe: usize,
    models: Vec<PathBuf>,
    order: Vec<usize>, // rows of the open chooser -> models
    picks: Vec<PathBuf>,
}

pub struct Agents {
    list: List,
    wiz: Option<Wizard>,
    /// the local models being found for recipe `.0` (the folders and caches can be slow to walk)
    scan: Option<(usize, Task<Vec<PathBuf>>)>,
}

impl Agents {
    pub fn new() -> Self {
        Self { list: List::new(0), wiz: None, scan: None }
    }

    /// Recipe `i`: first the local models, found in the background; `found` goes on from there.
    fn start(&mut self, i: usize, ctx: &Ctx) {
        if self.scan.is_some() {
            return;
        }
        let state = ctx.state.clone();
        self.scan = Some((i, Task::once(move || crate::models::all_paths(&state))));
    }

    fn found(&mut self, i: usize, models: Vec<PathBuf>, ctx: &mut Ctx) {
        if models.is_empty() {
            return ctx.error(tr!(
                "no local models: download one (menu › search HF)",
                "nessun modello locale: scaricane uno (menu › cerca su Hugging Face)"
            ));
        }
        self.wiz = Some(Wizard { recipe: i, models, order: vec![], picks: vec![] });
        self.ask_role(ctx);
    }

    fn ask_role(&mut self, ctx: &mut Ctx) {
        let Some(w) = self.wiz.as_mut() else { return };
        let r = &RECIPES[w.recipe];
        let role = &r.roles[w.picks.len()];
        let sug = agent::suggest(role, &w.models);
        w.order = sug.iter().map(|s| s.0).collect();
        let items: Vec<Choice> = sug
            .iter()
            .map(|&(i, good)| {
                let p = &w.models[i];
                let note = if good { sp(tr!("● a good fit", "● adatto"), st(OK)) } else { cell("") };
                (p.clone(), preset::model_size(p), note)
            })
            .collect();
        let step = w.picks.len() + 1;
        let title = format!("{} · {} ({step}/{}): {}", pick(r.name), role.id, r.roles.len(), pick(role.what));
        ctx.ask("role", model_picker(&title, "", &items, 0));
    }

    fn picked(&mut self, k: usize, ctx: &mut Ctx) -> Act {
        let Some(w) = self.wiz.as_mut() else { return Act::None };
        let Some(&m) = w.order.get(k) else { return Act::None };
        w.picks.push(w.models[m].clone());
        let r = &RECIPES[w.recipe];
        if w.picks.len() < r.roles.len() {
            self.ask_role(ctx);
            return Act::None;
        }
        let picks = std::mem::take(&mut w.picks);
        self.wiz = None;
        let name = agent::apply(&mut ctx.state, r, &picks);
        ctx.save();
        ctx.toast(
            trf!(
                "✓ profile «{name}» ready: check the presets and start it with a",
                "✓ profilo «{name}» pronto: controlla i preset e avvia con a"
            ),
            OK,
        );
        Act::Push(Box::new(Editor::new(&name)))
    }

    /// The recipe under the cursor.
    fn recipe(&self) -> &'static Recipe {
        &RECIPES[self.list.sel.min(RECIPES.len() - 1)]
    }

    fn detail(&self, ctx: &Ctx) -> Vec<Line<'static>> {
        let r = self.recipe();
        let mut t = vec![Line::from(sp(pick(r.desc), st(FG))), Line::default()];
        for role in r.roles {
            let set: Vec<String> = role.set.iter().map(|(k, v)| format!("{k} {v}")).collect();
            t.push(Line::from(vec![
                sp(format!("• {:<10}", role.id), bold(SLOT)),
                sp(format!("{} ", pick(role.what)), st(FG)),
                sp(format!("→ {}", set.join(" · ")), st(DIM)),
            ]));
        }
        if !r.opts.is_empty() {
            let o: Vec<String> = r.opts.iter().map(|(k, v)| format!("{k} {v}")).collect();
            t.push(Line::from(vec![sp("• router     ", bold(WARN)), sp(o.join(" · "), st(DIM))]));
        }
        t.push(Line::default());
        if self.scan.is_some() {
            let msg = tr!("looking for the local models…", "cerco i modelli locali…");
            t.push(Line::from(sp(format!("{} {msg}", spinner()), st(LOAD))));
        }
        let made = ctx.state.routers.contains_key(r.key);
        t.push(Line::from(sp(
            if made {
                trf!(
                    "profile «{}» already made: enter makes it again with the models you pick · p opens it · e exports",
                    "profilo «{}» già creato: invio lo rifà coi modelli che scegli · p lo apre · e esporta",
                    r.key
                )
            } else {
                trf!(
                    "enter: pick a model per role → the multi-model profile «{}» is born",
                    "invio: scegli un modello per ruolo → nasce il profilo multi-modello «{}»",
                    r.key
                )
            },
            st(CYAN),
        )));
        t.push(Line::from(sp(
            tr!(
                "then: configs for OpenCode, Qwen Code, Open WebUI, Continue, Cline / Roo, aider, Python and environment variables, and a test of each model",
                "poi: config per OpenCode, Qwen Code, Open WebUI, Continue, Cline / Roo, aider, Python e variabili d'ambiente, e un test di ogni modello"
            ),
            st(DIM),
        )));
        t
    }
}

impl Screen for Agents {
    fn title(&self) -> String {
        tr!("agents and flows", "agent e flussi").into()
    }

    fn keys(&self, ctx: &Ctx) -> Vec<Key> {
        let mut k = vec![(KeyCode::Enter, tr!("enter", "invio"), tr!("use the recipe", "usa la ricetta"))];
        if ctx.state.routers.contains_key(self.recipe().key) {
            k.extend([
                (KeyCode::Char('p'), "p", tr!("open profile", "apri profilo")),
                (KeyCode::Char('e'), "e", tr!("export", "esporta")),
            ]);
        }
        k.push((KeyCode::Esc, "esc", tr!("back", "indietro")));
        k
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let h = RECIPES.len() as u16 + 4;
        let [table, detail] = Layout::vertical([Constraint::Length(h), Constraint::Fill(1)]).areas(area);
        let rows = RECIPES
            .iter()
            .map(|r| {
                let prof = match (ctx.state.routers.contains_key(r.key), running(ctx, r.key)) {
                    (_, Some(_)) => sp(trf!("● {} running", "● {} attivo", r.key), bold(OK)),
                    (true, None) => sp(trf!("profile {}", "profilo {}", r.key), st(FG)),
                    _ => sp("—", st(DIM)),
                };
                vec![sp(pick(r.name), bold(FG)), cell(r.roles.len().to_string()), sp(pick(r.what), st(DIM)), prof]
            })
            .collect();
        let blk = panel(tr!("recipes", "ricette"), SIDE);
        let inner = blk.inner(table);
        f.render_widget(blk, table);
        let head = [
            tr!("recipe", "ricetta"),
            tr!("models", "modelli"),
            tr!("what it sets", "cosa imposta"),
            tr!("profile", "profilo"),
        ];
        self.list.draw(f, inner, &head, rows, ctx);
        f.render_widget(
            Paragraph::new(self.detail(ctx)).wrap(Wrap { trim: false }).block(panel(tr!("detail", "dettaglio"), DIM)),
            detail,
        );
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        match ev {
            Ev::Answer("role", Answer::Pick(k)) => return self.picked(*k, ctx),
            Ev::Answer("role", _) => {
                self.wiz = None;
                return Act::None;
            }
            Ev::Answer(..) => return Act::None,
            _ => {}
        }
        if let Some(Hit::Open(i)) = self.list.on(ev) {
            self.start(i, ctx);
            return Act::None;
        }
        let key_name = self.recipe().key;
        let made = ctx.state.routers.contains_key(key_name);
        match key(ev) {
            Some(KeyCode::Char('p')) if made => Act::Push(Box::new(Editor::new(key_name))),
            Some(KeyCode::Char('e')) if made => Act::Push(Box::new(Export::new(ctx, key_name))),
            _ => Act::Pass,
        }
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if let Some((i, task)) = self.scan.as_mut()
            && let Some(models) = task.poll().pop()
        {
            let i = *i;
            self.scan = None;
            self.found(i, models, ctx);
        }
        Act::None
    }
}

// -- export ----------------------------------------------------------------------------------------

/// A profile's client configs (tabs), copy / save, and a test of each model of the running router.
pub struct Export {
    name: String,
    /// a router on another computer (its Server::id): the configs follow it, not a profile here
    server: Option<u64>,
    fmt: usize,
    texts: Vec<(String, String, String)>, // per format: file, where it goes, text
    lacking: Vec<bool>,                   // per format: the server wants a key and its client has none
    /// the keys the texts were made with: never shown, even once the router has stopped or gone
    secrets: Vec<String>,
    /// a router of another computer whose host sent only the key Corral uses there (an older
    /// Corral): every format got that one
    one_key: bool,
    ids: Vec<String>,
    view: ScrollView, // the config shown: a document, opened at its top
    tabs: Zones<usize>,
    results: Vec<Option<Result<String, String>>>,
    task: Option<Task<(usize, Result<String, String>)>>,
}

impl Export {
    pub fn new(ctx: &Ctx, name: &str) -> Self {
        Self::make(ctx, name.into(), None)
    }

    /// The configs of the router `id` of `ctx.servers`, on another computer: they point at its
    /// tunnel here, with the models its host listed.
    pub fn remote(ctx: &Ctx, id: u64) -> Self {
        let s = ctx.servers.iter().find(|s| s.id == id);
        let name = s.map(|s| format!("{}@{}", s.dash.alias(), s.host().unwrap_or(""))).unwrap_or_default();
        Self::make(ctx, name, Some(id))
    }

    fn make(ctx: &Ctx, name: String, server: Option<u64>) -> Self {
        let mut s = Self {
            name,
            server,
            fmt: 0,
            texts: vec![],
            lacking: vec![],
            secrets: vec![],
            one_key: false,
            ids: vec![],
            view: Self::document(),
            tabs: Zones::default(),
            results: vec![],
            task: None,
        };
        s.rebuild(ctx);
        s
    }

    fn document() -> ScrollView {
        let mut v = ScrollView::default().at_top();
        v.filterable = false;
        v
    }

    fn format(&mut self, i: usize) {
        (self.fmt, self.view) = (i, Self::document());
    }

    fn lines(&self) -> usize {
        self.texts[self.fmt].2.lines().count()
    }

    /// The running router the configs are for.
    fn live<'a>(&self, ctx: &'a Ctx) -> Option<&'a Server> {
        match self.server {
            Some(id) => ctx.servers.iter().find(|s| s.id == id && s.running()),
            None => running(ctx, &self.name),
        }
    }

    /// Where the configs point and what they list. The profile here: at its running router when
    /// there is one (its port may have moved).
    fn target(&self, ctx: &Ctx) -> agent::Target {
        if let Some(s) = self.server.and_then(|id| ctx.servers.iter().find(|s| s.id == id)) {
            let models = s.served().to_vec();
            // the host's whole key list (general and per client): each format gets its client's own
            // key. An older Corral there sends only the one it uses: every client gets that.
            let key = s.remote_keys().map_or_else(|| s.api_key.clone(), String::from);
            return agent::Target { name: self.name.clone(), base: s.base.clone(), key, models };
        }
        let prof = ctx.state.routers.get(&self.name).cloned().unwrap_or_default();
        let base = running(ctx, &self.name).map(|s| s.base.clone());
        agent::target(&ctx.state, &self.name, &prof, base.as_deref())
    }

    fn rebuild(&mut self, ctx: &Ctx) {
        let t = self.target(ctx);
        let remote = self.server.and_then(|id| ctx.servers.iter().find(|s| s.id == id));
        self.one_key = remote.is_some_and(|s| s.remote_keys().is_none() && !s.api_key.trim().is_empty());
        self.ids = t.models.iter().map(|m| m.id.clone()).collect();
        self.texts = (0..FORMATS.len()).map(|i| agent::render(i, &t)).collect();
        self.lacking = (0..FORMATS.len()).map(|i| t.lacks_key(i)).collect();
        self.secrets = preset::Keys::parse(&t.key).all().into_iter().map(String::from).collect();
        if !t.key.trim().is_empty() {
            self.secrets.push(t.key.clone());
        }
    }

    fn test(&mut self, ctx: &mut Ctx) {
        let Some(s) = self.live(ctx) else {
            return ctx.error(tr!(
                "the router isn't running: start it and try again",
                "il router non è attivo: avvialo e riprova"
            ));
        };
        let (base, key) = (s.base.clone(), s.api_key.clone());
        let t = self.target(ctx);
        self.results = vec![None; t.models.len()];
        self.task = Some(Task::spawn(move |tx| {
            for (i, m) in t.models.iter().enumerate() {
                if tx.send((i, agent::test(&base, &key, m))).is_err() {
                    return;
                }
            }
        }));
    }

    fn save(&self, ctx: &mut Ctx) {
        let (file, _, text) = &self.texts[self.fmt];
        let dir = BASE.join("export").join(crate::installs::sanitize(&self.name));
        let path = dir.join(file);
        // private: the configs hold the API key
        match fs::create_dir_all(&dir).and_then(|()| write_private(&path, text)) {
            Ok(()) => ctx.toast(trf!("✓ saved to {}", "✓ salvato in {}", short(&ps(&path))), OK),
            Err(e) => ctx.error(format!("{}: {e}", path.display())),
        }
    }
}

impl Screen for Export {
    fn title(&self) -> String {
        trf!("export · {}", "esporta · {}", self.name)
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::Tab, "tab", tr!("format", "formato")),
            (KeyCode::Char('c'), "c", tr!("copy", "copia")),
            (KeyCode::Char('w'), "w", tr!("save", "salva")),
            (KeyCode::Char('t'), "t", tr!("try the models", "prova i modelli")),
            (KeyCode::PageDown, tr!("pgup/dn", "pgsu/giù"), tr!("scroll", "scorri")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let tests: Vec<Line> = self
            .results
            .iter()
            .zip(&self.ids)
            .map(|(r, id)| {
                let (mark, msg, color) = match r {
                    None => (spinner().to_string(), tr!("running…", "in corso…").to_string(), WARN),
                    Some(Ok(m)) => ("✓".into(), m.clone(), OK),
                    Some(Err(e)) => ("✖".into(), e.clone(), ERR),
                };
                Line::from(vec![sp(format!("{mark} {id}  "), bold(color)), sp(msg, st(FG))])
            })
            .collect();
        let tests_h = if tests.is_empty() { 0 } else { (wrapped(&tests, area.width.saturating_sub(4)) + 2).min(12) };
        let [tabs, body, hint, tests_area] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(tests_h),
        ])
        .areas(area);
        let items: Vec<(&str, bool)> = FORMATS.iter().enumerate().map(|(i, n)| (pick(*n), i == self.fmt)).collect();
        self.tabs.clear();
        for (i, r) in buttons(f, tabs, &items, SIDE, ctx).into_iter().enumerate() {
            self.tabs.add(r, i);
        }
        let (file, place, text) = &self.texts[self.fmt];
        // the API key (the profile's, or the one the running router got) never shows; c copies it
        let here = ctx.state.routers.get(&self.name).filter(|_| self.server.is_none());
        let mut secrets: Vec<String> =
            here.map(|p| router::keys(p).all().into_iter().map(String::from).collect()).unwrap_or_default();
        secrets.extend(self.live(ctx).map(|s| s.api_key.clone()));
        secrets.extend(self.secrets.iter().cloned());
        secrets.sort_by_key(|k| std::cmp::Reverse(k.len())); // a key inside a longer value: the value first
        let mut shown = text.clone();
        for key in secrets.iter().filter(|k| !k.is_empty()) {
            shown = shown.replace(key, "•••");
        }
        let lines: Vec<Line> = shown.lines().map(|l| Line::from(sp(l.to_string(), st(FG)))).collect();
        let blk = panel(file, SLOT);
        let inner = blk.inner(body);
        let range = self.view.range(body, inner, lines.len());
        f.render_widget(blk, body);
        f.render_widget(Paragraph::new(lines[range].to_vec()), inner);
        self.view.scrollbar(f, inner, lines.len());
        let live = if self.live(ctx).is_some() {
            tr!("router running", "router attivo")
        } else {
            tr!("router not started", "router non avviato")
        };
        let note = if self.lacking.get(self.fmt).copied().unwrap_or(false) {
            let client = agent::CLIENTS[self.fmt][0];
            sp(
                trf!(
                    "⚠ no key for this client: add one named «{client}» (or a general one) in the profile's API keys",
                    "⚠ nessuna chiave per questo client: aggiungine una di nome «{client}» (o una generale) nelle API key del profilo"
                ),
                st(WARN),
            )
        } else if self.one_key {
            // its host (an older Corral) told this computer only the key Corral uses there
            sp(
                tr!(
                    "⚠ a router of another computer: every format gets the key Corral uses there; its clients' own keys are exported on its host",
                    "⚠ router di un altro computer: ogni formato riceve la chiave che Corral usa lì; le chiavi dei singoli client si esportano sul suo host"
                ),
                st(WARN),
            )
        } else {
            sp(trf!("where: {place} · {live}", "dove: {place} · {live}"), st(DIM))
        };
        f.render_widget(Paragraph::new(note), hint);
        if !tests.is_empty() {
            let blk = panel(tr!("models' test", "prova dei modelli"), CYAN);
            f.render_widget(Paragraph::new(tests).wrap(Wrap { trim: true }).block(blk), tests_area);
        }
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if let Some(p) = click(ev)
            && let Some(i) = self.tabs.at(p)
        {
            self.format(i);
            return Act::None;
        }
        if !matches!(key(ev), Some(KeyCode::Char(' '))) && self.view.on(ev, self.lines(), ctx) {
            return Act::None; // (space would only "pause" a text that doesn't move)
        }
        match key(ev) {
            Some(KeyCode::Tab | KeyCode::Right) => self.format((self.fmt + 1) % FORMATS.len()),
            Some(KeyCode::BackTab | KeyCode::Left) => self.format((self.fmt + FORMATS.len() - 1) % FORMATS.len()),
            Some(KeyCode::Char('c')) => {
                let text = self.texts[self.fmt].2.clone();
                copy(ctx, &text);
            }
            Some(KeyCode::Char('w')) => self.save(ctx),
            Some(KeyCode::Char('t')) => self.test(ctx),
            _ => return Act::Pass,
        }
        Act::None
    }

    fn tick(&mut self, _ctx: &mut Ctx) -> Act {
        if let Some(t) = self.task.as_mut() {
            for (i, r) in t.poll() {
                if let Some(slot) = self.results.get_mut(i) {
                    *slot = Some(r);
                }
            }
        }
        Act::None
    }

    fn resume(&mut self, ctx: &mut Ctx) {
        self.rebuild(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::tests::{Harness, ctx};

    #[test]
    fn every_client_format_copies_and_saves() {
        let mut h = Harness::new(Box::new(Export::new(&ctx(), "clients")), ctx());
        for (i, name) in FORMATS.iter().enumerate() {
            let (file, _, _) = agent::render(
                i,
                &agent::Target { name: "clients".into(), base: String::new(), key: String::new(), models: vec![] },
            );
            let screen = h.draw();
            assert!(screen.contains(file.as_str()), "{} shows {file}: {screen}", pick(*name));
            h.key(KeyCode::Char('c')).key(KeyCode::Char('w'));
            let path = BASE.join("export").join("clients").join(&file);
            assert!(path.is_file(), "{} saved to {}", pick(*name), path.display());
            h.key(KeyCode::Tab);
        }
        assert!(h.draw().contains("opencode.json"), "back to the first one");
    }

    #[test]
    fn an_export_says_when_its_client_has_no_key() {
        let mut c = ctx();
        let mut prof = router::Profile::default();
        let mut keys = preset::Keys::default();
        let own = keys.add("opencode").unwrap();
        router::set_keys(&mut prof, &keys);
        c.state.routers.insert("chiavi".into(), prof);
        let mut h = Harness::new(Box::new(Export::new(&c, "chiavi")), c);
        let screen = h.draw();
        assert!(!screen.contains("nessuna chiave per questo client"), "OpenCode has its own: {screen}");
        assert!(!screen.contains(&own), "{screen}");
        h.key(KeyCode::Tab); // Qwen Code: none of its own, no general one
        let screen = h.draw();
        assert!(screen.contains("nessuna chiave per questo client") && screen.contains("«qwen-code»"), "{screen}");
    }

    /// A profile with client keys only (aider, open-webui), its router running here: each format
    /// gets its own client's key, never Corral's own (R2-1), and no key shows on the screen.
    #[test]
    fn a_running_routers_exports_give_each_client_its_key() {
        let _servers = crate::fake::shared_servers();
        let mut c = ctx();
        let mut prof = router::Profile::default();
        let mut keys = preset::Keys::default();
        let aider = keys.add("aider").unwrap();
        let webui = keys.add("open-webui").unwrap();
        router::set_keys(&mut prof, &keys);
        c.state.routers.insert("r2keys".into(), prof);
        let info = crate::dashboard::Info { alias: "r2keys".into(), router: true, ..Default::default() };
        let mut s = crate::tui::models::kit::sleeper(info);
        s.api_key = aider.clone(); // the key file's first line: what Corral itself uses
        c.servers.push(s);
        let e = Export::new(&c, "r2keys");
        assert!(e.live(&c).is_some(), "the router runs");
        let text = |i: usize| e.texts[i].2.clone();
        assert!(text(4).contains(&webui) && !text(4).contains(&aider), "Open WebUI: {}", text(4));
        assert!(text(7).contains(&aider) && !text(7).contains(&webui), "aider: {}", text(7));
        let mut h = Harness::new(Box::new(e), c);
        for _ in FORMATS {
            let screen = h.draw();
            assert!(!screen.contains(&aider[..12]) && !screen.contains(&webui[..12]), "{screen}");
            h.key(KeyCode::Tab);
        }
    }

    /// The configs of a router on another computer: its key never shows, even once it has stopped
    /// (R4-4).
    #[test]
    fn a_remote_routers_key_stays_hidden_after_it_stops() {
        let _servers = crate::fake::shared_servers();
        let mut c = ctx();
        let mut s = crate::tui::models::kit::sleeper(crate::dashboard::Info {
            alias: "r4-remote".into(),
            ..Default::default()
        });
        s.api_key = "SECRETSECRETSECRETSECRET".into();
        let id = s.id;
        c.servers.push(s);
        let mut k = crate::tui::models::kit::Kit::new(Box::new(Export::remote(&c, id)), c);
        k.key(KeyCode::Tab); // Qwen Code: its env has the key
        assert!(!k.draw().contains("SECRETSECRET"), "{}", k.draw());
        assert!(k.draw().contains("ogni formato riceve la chiave che Corral usa lì"), "{}", k.draw());
        k.ctx().servers[0].stop();
        k.tick_until(|k| !k.app.ctx.servers[0].running());
        assert!(!k.draw().contains("SECRETSECRET"), "{}", k.draw());
        k.ctx().servers.clear(); // gone from the list too
        assert!(!k.draw().contains("SECRETSECRET"), "{}", k.draw());
    }

    /// A router on another computer whose host sends its whole key list in watch's hello (R2-1):
    /// each format gets its own client's key, the general one goes to the clients with none, no
    /// key shows, and there is no "one key for all" warning.
    #[test]
    fn a_remote_routers_exports_give_each_client_its_key() {
        let _servers = crate::fake::shared_servers();
        let mut keys = preset::Keys::default();
        keys.general.push(preset::new_key().unwrap());
        let aider = keys.add("aider").unwrap();
        let webui = keys.add("open-webui").unwrap();
        let general = keys.general[0].clone();
        // what `corral watch` on the host writes, replayed from a file instead of ssh
        let dir = crate::common::home().join("r2-remote-keys");
        fs::create_dir_all(&dir).unwrap();
        let wire = dir.join("wire.txt");
        let hello = serde_json::json!({"key": general, "keys": keys.value()});
        fs::write(&wire, format!("\u{1e}hello {hello}\n\u{1e}end\n")).unwrap();
        #[cfg(windows)]
        let cat = {
            let mut c = std::process::Command::new("cmd");
            std::os::windows::process::CommandExt::raw_arg(c.args(["/C", "type"]), format!("\"{}\"", wire.display()));
            c
        };
        #[cfg(not(windows))]
        let cat = {
            let mut c = std::process::Command::new("cat");
            c.arg(&wire);
            c
        };
        let link = crate::remote::connect(cat, 18396).unwrap();
        let host_run = crate::remote::Running {
            pid: 1,
            url: "http://localhost:18301".into(),
            health: "ok".into(),
            started: 1,
            keep: true,
            log: "/home/ada/.corral/logs/llama.log".into(),
            info: crate::dashboard::Info { alias: "r2-remote".into(), router: true, ..Default::default() },
            served: vec![],
        };
        let s = Server::remote("ws", &host_run, link);
        assert_eq!(s.remote_keys(), Some(keys.value().as_str()));
        let id = s.id;
        let mut c = ctx();
        c.servers.push(s);
        let e = Export::remote(&c, id);
        let text = |i: usize| e.texts[i].2.clone();
        assert!(text(4).contains(&webui) && !text(4).contains(&aider), "Open WebUI: {}", text(4));
        assert!(text(7).contains(&aider) && !text(7).contains(&webui), "aider: {}", text(7));
        assert!(text(1).contains(&general) && !text(1).contains(&aider), "Qwen Code: {}", text(1));
        assert!(!e.lacking.iter().any(|&l| l), "every client has a key");
        let mut h = Harness::new(Box::new(e), c);
        for _ in FORMATS {
            let screen = h.draw();
            for k in [&aider, &webui, &general] {
                assert!(!screen.contains(&k[..12]), "{screen}");
            }
            assert!(!screen.contains("ogni formato riceve la chiave"), "{screen}");
            h.key(KeyCode::Tab);
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// R4-12: a recipe finds the local models in the background (no folder walk in on()), then
    /// asks for the first role.
    #[test]
    fn a_recipe_finds_the_models_in_the_background() {
        let dir = crate::hub::models_dir().join("test__R4Agents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("R4Agents-Q4_0.gguf"), b"GGUF r4").unwrap();
        let mut k = crate::tui::models::kit::Kit::new(Box::new(Agents::new()), ctx());
        k.draw();
        k.key(KeyCode::Enter);
        assert!(!k.modal_open(), "the chooser comes from tick: {}", k.draw());
        k.tick_until(|k| k.modal_open());
        assert!(k.draw().contains("(1/"), "{}", k.draw());
        let _ = std::fs::remove_dir_all(dir);
    }
}
