//! Multi-model screens: the profiles, a profile's editor (its models with their presets, the
//! router options) and the live view of a running router (its models, load/unload, the log).

use std::path::{Path, PathBuf};

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use super::config::{ApiKeys, Config, KeyScope, keys_summary};
use super::dashboard::{Test, quit_note, tone_color};
use super::view::ServerView;
use super::widgets::*;
use super::{Act, Answer, Ctx, Ev, Key, Screen, Task, agent, answer};
use crate::common::*;
use crate::lang::pick;
use crate::preset::{self, Choices};
use crate::router::{self, Entry, OPTS, Profile};
use crate::server::Server;
use crate::{agent as recipes, installs, server};

/// The running router of profile `name` on this computer.
pub fn running<'a>(ctx: &'a Ctx, name: &str) -> Option<&'a Server> {
    ctx.servers.iter().find(|s| s.dash.is_router() && s.dash.alias() == name && s.running() && s.host().is_none())
}

/// Start profile `name` (or show it when it already runs); the port moves if it's taken.
pub fn launch(ctx: &mut Ctx, name: &str) -> Result<Box<dyn Screen>, String> {
    if let Some(s) = running(ctx, name) {
        return Ok(Box::new(RouterLive::attach(s.id)));
    }
    let inst =
        ctx.hw.inst.clone().ok_or(tr!("no active llama.cpp install", "nessuna installazione di llama.cpp attiva"))?;
    let launch = server::profile_launch(&ctx.state, &inst, &ctx.hw.version, name)?;
    // profile_launch found the profile
    let models: Vec<String> = ctx.state.routers[name].models.iter().map(|e| e.model.clone()).collect();
    for model in models {
        ctx.state.last_used.insert(model, stamp());
    }
    ctx.save();
    for note in &launch.notes {
        ctx.toast(format!("⚠ {note}"), WARN);
    }
    let s = Server::start(&launch, vec![])?;
    let id = s.id;
    ctx.servers.push(s);
    Ok(Box::new(RouterLive::attach(id)))
}

fn launched(ctx: &mut Ctx, name: &str) -> Act {
    match launch(ctx, name) {
        Ok(s) => Act::Push(s),
        Err(e) => {
            ctx.error(e);
            Act::None
        }
    }
}

// -- profiles ------------------------------------------------------------------------------------

pub struct Profiles {
    list: List,
    target: String, // profile the open rename/delete question is about
    /// each profile's models on disk: read again after a change, not at every frame
    sizes: Option<Vec<(String, u64)>>,
}

impl Profiles {
    pub fn new() -> Self {
        Self { list: List::new(0), target: String::new(), sizes: None }
    }
}

fn new_profile_prompt() -> Modal {
    Modal::prompt(
        tr!("new multi-model profile", "nuovo profilo multi-modello"),
        tr!("a name, e.g. \"coding\"", "un nome, es. \"coding\""),
        "",
    )
}

impl Screen for Profiles {
    fn title(&self) -> String {
        tr!("multi-model", "multi-modello").into()
    }

    fn keys(&self, ctx: &Ctx) -> Vec<Key> {
        let mut k = vec![
            (KeyCode::Enter, tr!("enter", "invio"), tr!("open", "apri")),
            (KeyCode::Char('n'), "n", tr!("new", "nuovo")),
        ];
        if !ctx.state.routers.is_empty() {
            k.extend([
                (KeyCode::Char('a'), "a", tr!("start", "avvia")),
                (KeyCode::Char('r'), "r", tr!("rename", "rinomina")),
                (KeyCode::Char('x'), "x", tr!("delete", "elimina")),
            ]);
        }
        k.extend([
            (KeyCode::Char('g'), "g", tr!("agent recipes", "ricette agent")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]);
        k
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let [intro, table] = Layout::vertical([Constraint::Length(3), Constraint::Fill(1)]).areas(area);
        let text = tr!(
            "Several models behind one endpoint: llama-server in router mode loads them at startup or at the first \
             request, each with its Corral preset. Clients pick the model with the \"model\" field. \
             g: ready-made profiles for agents, multi-agent and RAG.",
            "Più modelli su un solo endpoint: llama-server in modalità router li carica all'avvio o alla prima \
             richiesta, ognuno col suo preset di Corral. I client scelgono il modello col campo \"model\". \
             g: profili pronti per agent, multi-agent e RAG."
        );
        f.render_widget(Paragraph::new(sp(text, st(DIM))).wrap(Wrap { trim: true }), intro);
        let sizes = self
            .sizes
            .get_or_insert_with(|| ctx.state.routers.iter().map(|(n, p)| (n.clone(), router::total_size(p))).collect());
        let mut rows: Vec<_> = ctx
            .state
            .routers
            .iter()
            .map(|(name, p)| {
                let o = router::opts(p);
                let state = match running(ctx, name) {
                    Some(s) => sp(trf!("● running · pid {}", "● attivo · pid {}", s.pid), bold(OK)),
                    None => sp("—", st(DIM)),
                };
                let on_disk = sizes.iter().find(|(n, _)| n == name).map_or(0, |x| x.1);
                vec![
                    sp(name.clone(), bold(FG)),
                    cell(p.models.len().to_string()),
                    cell(format!("{}:{}", o["host"], o["port"])),
                    state,
                    sp(size(on_disk), st(DIM)),
                ]
            })
            .collect();
        rows.push(vec![sp(tr!("+ new profile…", "+ nuovo profilo…"), st(CYAN))]);
        let head = [
            tr!("profile", "profilo"),
            tr!("models", "modelli"),
            "endpoint",
            tr!("state", "stato"),
            tr!("on disk", "su disco"),
        ];
        self.list.draw(f, table, &head, rows, ctx);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        let names: Vec<String> = ctx.state.routers.keys().cloned().collect();
        if let Ev::Answer(tag, a) = ev {
            let t = self.target.clone();
            self.sizes = None;
            match (*tag, a) {
                ("new", Answer::Text(n)) if !n.is_empty() => {
                    if ctx.state.routers.contains_key(n) {
                        ctx.error(trf!("a profile «{n}» already exists", "esiste già un profilo «{n}»"));
                    } else {
                        ctx.state.routers.insert(n.clone(), Profile::default());
                        ctx.save();
                        self.list.sel = ctx.state.routers.keys().position(|k| k == n).unwrap_or(0);
                        return Act::Push(Box::new(Editor::new(n)));
                    }
                }
                ("rename", Answer::Text(n)) if !n.is_empty() && *n != t => {
                    if ctx.state.routers.contains_key(n) {
                        ctx.error(trf!("a profile «{n}» already exists", "esiste già un profilo «{n}»"));
                    } else if let Some(p) = ctx.state.routers.remove(&t) {
                        ctx.state.routers.insert(n.clone(), p);
                        let _ = std::fs::remove_file(router::ini_path(&t));
                        ctx.save();
                    }
                }
                ("delete", Answer::Yes) => {
                    ctx.state.routers.remove(&t);
                    let _ = std::fs::remove_file(router::ini_path(&t));
                    ctx.save();
                }
                _ => {}
            }
            return Act::None;
        }
        if let Some(Hit::Open(i)) = self.list.on(ev) {
            if let Some(n) = names.get(i) {
                return Act::Push(Box::new(Editor::new(n)));
            }
            ctx.ask("new", new_profile_prompt());
            return Act::None;
        }
        let cur = names.get(self.list.sel).cloned();
        let busy = cur.as_deref().is_some_and(|n| running(ctx, n).is_some());
        match (key(ev), cur) {
            (Some(KeyCode::Char('n')), _) => ctx.ask("new", new_profile_prompt()),
            (Some(KeyCode::Char('a')), Some(n)) => return launched(ctx, &n),
            (Some(KeyCode::Char('r' | 'x')), Some(_)) if busy => {
                ctx.error(tr!("the profile is running: stop it first", "il profilo è in esecuzione: fermalo prima"))
            }
            (Some(KeyCode::Char('r')), Some(n)) => {
                ctx.ask("rename", Modal::prompt(tr!("rename the profile", "rinomina il profilo"), "", &n));
                self.target = n;
            }
            (Some(KeyCode::Char('x')), Some(n)) => {
                ctx.ask(
                    "delete",
                    Modal::ask(
                        &trf!(
                            "delete the profile «{n}»? (the models' presets stay)",
                            "elimino il profilo «{n}»? (i preset dei modelli restano)"
                        ),
                        false,
                    ),
                );
                self.target = n;
            }
            (Some(KeyCode::Char('g')), _) => return Act::Push(Box::new(agent::Agents::new())),
            _ => return Act::Pass,
        }
        Act::None
    }

    fn resume(&mut self, _ctx: &mut Ctx) {
        self.sizes = None; // the editor may have added or removed models
    }
}

// -- one profile ---------------------------------------------------------------------------------

fn opt_color(sec: &str) -> u32 {
    match sec {
        "router" => SLOT,
        "agent" => WARN,
        _ => DIM,
    }
}

/// What the editor shows from the disk (sizes, presets, the command): made again after a change.
struct Shown {
    install: String, // the install the command is for
    rows: Vec<Vec<Span<'static>>>,
    total: u64,
    cmd: String,
}

pub struct Editor {
    name: String,
    models: List,
    opts: OptionTable,
    on_opts: bool,       // keyboard focus: the router options (else the models)
    picks: Vec<PathBuf>, // models offered by the open chooser
    names: Vec<String>,  // presets offered by the open chooser
    act: usize,          // entry the open action menu (or the remove question) is about
    /// the editor edits the model's selected preset: the selection to put back afterwards
    restore: Option<(PathBuf, Option<String>)>,
    configuring: bool, // the preset editor is open on one of the models
    shown: Option<Shown>,
    changed: bool,   // edited while its router runs: a restart applies it
    refreshed: bool, // the free VRAM read again for this visit
}

impl Editor {
    pub fn new(name: &str) -> Self {
        let mut s = Self {
            name: name.into(),
            models: List::new(0),
            opts: OptionTable::default(),
            on_opts: false,
            picks: vec![],
            names: vec![],
            act: 0,
            restore: None,
            configuring: false,
            shown: None,
            changed: false,
            refreshed: false,
        };
        s.opts.list.set_len(OPTS.len());
        s
    }

    fn prof(&self, ctx: &Ctx) -> Profile {
        ctx.state.routers.get(&self.name).cloned().unwrap_or_default()
    }

    fn put(&mut self, ctx: &mut Ctx, p: Profile) {
        ctx.state.routers.insert(self.name.clone(), p);
        ctx.save();
        self.shown = None;
        self.changed |= running(ctx, &self.name).is_some();
    }

    fn show(&self, ctx: &Ctx) -> Shown {
        let prof = self.prof(ctx);
        let rows = prof
            .models
            .iter()
            .map(|e| {
                let m = Path::new(&e.model);
                let p = router::entry_preset(&ctx.state, e);
                let pname = if e.preset.is_empty() { preset::preset_name(&ctx.state, m) } else { e.preset.clone() };
                let file = sp(fname(&e.model).to_string(), if m.is_file() { st(FG) } else { st(ERR) });
                let rule = prof.rules.get(&e.id).cloned().unwrap_or_default();
                let gpu = router::model_gpu(&ctx.state, &prof, &e.id).unwrap_or_default();
                vec![
                    sp(e.id.clone(), bold(FG)),
                    file,
                    cell(pname),
                    sp(rule_text(&rule), if rule.is_empty() { st(DIM) } else { st(SLOT) }),
                    sp(gpu_text(&gpu.0, &gpu.1), if gpu.0.is_empty() { st(DIM) } else { st(FG) }),
                    if e.startup {
                        sp(tr!("at startup", "all'avvio"), st(OK))
                    } else {
                        sp(tr!("on request", "a richiesta"), st(DIM))
                    },
                    cell(p["usage"].clone()),
                    sp(
                        format!(
                            "ctx {}",
                            if p["ctx"] == "0" { tr!("model", "modello").into() } else { p["ctx"].clone() }
                        ),
                        st(DIM),
                    ),
                    sp(size(preset::model_size(m)), st(DIM)),
                ]
            })
            .collect();
        let (install, cmd) = match &ctx.hw.inst {
            Some(i) => {
                let srv = installs::server(i);
                let c =
                    router::command(&srv, &router::ini_path(&self.name), &prof, preset::cached_flags(&srv).as_deref());
                (i.name.clone(), masked(&shell_join(&c), &router::keys(&prof).all()))
            }
            None => (String::new(), "—".into()),
        };
        Shown { install, rows, total: router::total_size(&prof), cmd }
    }

    fn add(&mut self, ctx: &mut Ctx) {
        let models = crate::models::all_paths(&ctx.state);
        if models.is_empty() {
            return ctx.error(tr!(
                "no local models: download one (menu › search HF)",
                "nessun modello locale: scaricane uno (menu › cerca su Hugging Face)"
            ));
        }
        let items: Vec<Choice> = models
            .iter()
            .map(|p| {
                let dir = p.parent().map_or(String::new(), |d| short(&ps(d)));
                (p.clone(), preset::model_size(p), sp(dir, st(DIM)))
            })
            .collect();
        self.picks = models;
        let title = tr!("add a model to the profile", "aggiungi un modello al profilo");
        ctx.ask("add", model_picker(title, tr!("folder", "cartella"), &items, 0));
    }

    /// Remove entry `i`, after a question (B35: one key took a model out of the profile).
    fn ask_remove(&mut self, i: usize, ctx: &mut Ctx) {
        let Some(e) = self.prof(ctx).models.get(i).cloned() else { return };
        self.act = i;
        let q = trf!(
            "remove {} from the profile? (the file and its presets stay)",
            "tolgo {} dal profilo? (il file e i suoi preset restano)",
            e.id
        );
        ctx.ask("remove", Modal::ask(&q, false));
    }

    fn actions(&mut self, i: usize, ctx: &mut Ctx) {
        let prof = self.prof(ctx);
        let Some(e) = prof.models.get(i) else { return self.add(ctx) };
        self.act = i;
        let pname =
            if e.preset.is_empty() { preset::preset_name(&ctx.state, Path::new(&e.model)) } else { e.preset.clone() };
        let others = preset::preset_names(&ctx.state, Path::new(&e.model)).join(", ");
        let rule = prof.rules.get(&e.id).cloned().unwrap_or_default();
        let gpu = router::model_gpu(&ctx.state, &prof, &e.id).unwrap_or_default();
        let rows = vec![
            vec![
                cell(trf!("edit the preset «{pname}»", "modifica il preset «{pname}»")),
                sp(tr!("the same editor as a single server", "lo stesso editor del server singolo"), st(DIM)),
            ],
            vec![cell(tr!("use another preset…", "usa un altro preset…")), sp(others, st(DIM))],
            vec![
                cell(tr!("change id…", "cambia id…")),
                sp(
                    tr!("the name clients send in the model field", "il nome che i client mandano nel campo model"),
                    st(DIM),
                ),
            ],
            vec![
                cell(if e.startup {
                    tr!("load it at the first request", "caricalo alla prima richiesta")
                } else {
                    tr!("load it when the router starts", "caricalo all'avvio del router")
                }),
                sp(
                    if e.startup {
                        tr!("now: at startup", "ora: all'avvio")
                    } else {
                        tr!("now: at the first request", "ora: alla prima richiesta")
                    },
                    st(DIM),
                ),
            ],
            vec![
                cell(if rule.pin {
                    tr!("unpin: the router may unload it", "togli il pin: il router può scaricarlo")
                } else {
                    tr!("pin: loaded again whenever unloaded", "pin: ricaricato ogni volta che viene scaricato")
                }),
                sp(tr!("applies at once", "vale subito"), st(DIM)),
            ],
            vec![
                cell(tr!("unload when idle…", "scarica se inattivo…")),
                sp(
                    match rule.ttl_min {
                        Some(m) => trf!("now: after {m} min without requests", "ora: dopo {m} min senza richieste"),
                        None => tr!("now: never (llama.cpp decides)", "ora: mai (decide llama.cpp)").into(),
                    },
                    st(DIM),
                ),
            ],
            vec![cell(tr!("GPU…", "GPU…")), sp(trf!("now: {}", "ora: {}", gpu_text(&gpu.0, &gpu.1)), st(DIM))],
            vec![
                cell(tr!("remove from the profile…", "togli dal profilo…")),
                sp(tr!("the file and its presets stay", "il file e i suoi preset restano"), st(DIM)),
            ],
        ];
        ctx.ask("act", Modal::choose(&e.id, &[tr!("action", "azione"), ""], rows, 0));
    }

    /// Open the preset editor on entry `i`'s preset.
    fn configure(&mut self, i: usize, ctx: &mut Ctx) -> Act {
        let Some(e) = self.prof(ctx).models.get(i).cloned() else { return Act::None };
        let model = PathBuf::from(&e.model);
        if !model.is_file() {
            ctx.error(trf!("{} no longer exists", "{} non esiste più", e.model));
            return Act::None;
        }
        if !e.preset.is_empty() {
            let before = ctx.state.preset_sel.get(&e.model).cloned();
            self.restore = Some((model.clone(), before));
            // a preset deleted elsewhere comes back empty (= the defaults), as the router runs it
            ctx.state.presets.entry(e.model.clone()).or_default().entry(e.preset.clone()).or_default();
            preset::select_preset(&mut ctx.state, &model, &e.preset);
        }
        self.configuring = true;
        Act::Push(Box::new(Config::new(ctx, &model, None)))
    }

    fn answer(&mut self, tag: &str, a: &Answer, ctx: &mut Ctx) -> Act {
        let mut prof = self.prof(ctx);
        let i = self.act;
        match (tag, a) {
            ("add", Answer::Pick(k)) if *k < self.picks.len() => {
                let model = self.picks[*k].clone();
                let taken: Vec<&str> = prof.models.iter().map(|e| e.id.as_str()).collect();
                let id = router::new_id(&preset::base_alias(&model), &taken);
                let pname = preset::preset_name(&ctx.state, &model);
                let startup = prof.models.is_empty();
                prof.models.push(Entry { id, model: ps(&model), preset: pname, startup });
                self.models.sel = prof.models.len() - 1;
                self.put(ctx, prof);
            }
            ("act", Answer::Pick(0)) => return self.configure(i, ctx),
            ("act", Answer::Pick(1)) => {
                let Some(e) = prof.models.get(i) else { return Act::None };
                self.names = preset::preset_names(&ctx.state, Path::new(&e.model));
                let rows = self.names.iter().map(|n| vec![cell(n.clone())]).collect();
                let sel = self.names.iter().position(|n| *n == e.preset).unwrap_or(0);
                ctx.ask("preset", Modal::choose(&trf!("presets of {}", "preset di {}", e.id), &["preset"], rows, sel));
            }
            ("preset", Answer::Pick(k)) if *k < self.names.len() && i < prof.models.len() => {
                prof.models[i].preset = self.names[*k].clone();
                self.put(ctx, prof);
            }
            ("act", Answer::Pick(2)) if i < prof.models.len() => {
                let hint = tr!("letters, digits, . _ - (e.g. coder)", "lettere, cifre, . _ - (es. coder)");
                ctx.ask("id", Modal::prompt(tr!("the model's id", "id del modello"), hint, &prof.models[i].id))
            }
            ("id", Answer::Text(t)) if i < prof.models.len() => {
                if !router::id_ok(t) {
                    ctx.error(trf!(
                        "invalid id «{t}»: letters, digits, . _ - only",
                        "id «{t}» non valido: solo lettere, cifre, . _ -"
                    ));
                } else if prof.models.iter().enumerate().any(|(j, e)| j != i && e.id == *t) {
                    ctx.error(trf!("the id «{t}» is already taken", "l'id «{t}» è già usato"));
                } else {
                    prof.models[i].id = t.clone();
                    self.put(ctx, prof);
                }
            }
            ("act", Answer::Pick(3)) if i < prof.models.len() => {
                prof.models[i].startup = !prof.models[i].startup;
                self.put(ctx, prof);
            }
            ("act", Answer::Pick(4)) if i < prof.models.len() => {
                let id = prof.models[i].id.clone();
                let mut rule = prof.rules.get(&id).cloned().unwrap_or_default();
                rule.pin = !rule.pin;
                router::set_rule(&mut prof, &id, rule);
                self.put_rules(ctx, prof);
            }
            ("act", Answer::Pick(5)) if i < prof.models.len() => {
                let cur =
                    prof.rules.get(&prof.models[i].id).and_then(|r| r.ttl_min).map_or(String::new(), |m| m.to_string());
                let hint = tr!(
                    "minutes without requests, then Corral unloads it for real (empty = never)",
                    "minuti senza richieste, poi Corral lo scarica davvero (vuoto = mai)"
                );
                ctx.ask("ttl", Modal::prompt(tr!("unload when idle", "scarica se inattivo"), hint, &cur));
            }
            ("ttl", Answer::Text(t)) if i < prof.models.len() => {
                let ttl = match t.trim() {
                    "" | "0" => None,
                    m => match m.parse::<u32>() {
                        Ok(m) => Some(m),
                        Err(_) => {
                            return self
                                .fail(ctx, trf!("«{m}» isn't a number of minutes", "«{m}» non è un numero di minuti"));
                        }
                    },
                };
                let id = prof.models[i].id.clone();
                let rule = router::Rule { ttl_min: ttl, ..prof.rules.get(&id).cloned().unwrap_or_default() };
                router::set_rule(&mut prof, &id, rule);
                self.put_rules(ctx, prof);
            }
            ("act", Answer::Pick(6)) if i < prof.models.len() => self.ask_gpu(i, ctx),
            ("gpu", Answer::Pick(k)) if i < prof.models.len() => {
                let n = ctx.hw.devs.len();
                match *k {
                    k if k < n => {
                        let dev = ctx.hw.devs[k].name.clone();
                        self.set_gpu(ctx, &prof, i, &dev, "");
                    }
                    k if k == n => self.set_gpu(ctx, &prof, i, "", ""),
                    _ => {
                        let (dev, ts) = router::model_gpu(&ctx.state, &prof, &prof.models[i].id).unwrap_or_default();
                        let hint = tr!(
                            "devices separated by commas, then the split: e.g. CUDA0,CUDA1 3,1",
                            "dispositivi separati da virgola, poi la ripartizione: es. CUDA0,CUDA1 3,1"
                        );
                        ctx.ask("gpus", Modal::prompt("GPU", hint, format!("{dev} {ts}").trim()));
                    }
                }
            }
            ("gpus", Answer::Text(t)) if i < prof.models.len() => {
                let mut words = t.split_whitespace();
                let (dev, ts) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
                self.set_gpu(ctx, &prof, i, dev, ts);
            }
            ("act", Answer::Pick(7)) => self.ask_remove(i, ctx),
            ("remove", Answer::Yes) if i < prof.models.len() => {
                let gone = prof.models.remove(i);
                self.put(ctx, prof);
                ctx.toast(trf!("removed {} from the profile", "tolto {} dal profilo", gone.id), OK);
            }
            ("opt", Answer::Pick(k)) => {
                if let Choices::List(c) = OPTS[self.opts.list.sel].choices
                    && let Some(v) = c.get(*k)
                {
                    self.set_opt(ctx, v);
                }
            }
            ("restart", Answer::Yes) => {
                if let Some(id) = running(ctx, &self.name).map(|s| s.id) {
                    match ctx.restart(id) {
                        Ok(()) => self.changed = false,
                        Err(e) => ctx.error(e),
                    }
                }
            }
            _ => {}
        }
        Act::None
    }

    fn fail(&mut self, ctx: &mut Ctx, e: String) -> Act {
        ctx.error(e);
        Act::None
    }

    /// Store changed rules: a running router's supervisor takes them at once, no restart.
    fn put_rules(&mut self, ctx: &mut Ctx, p: Profile) {
        ctx.state.routers.insert(self.name.clone(), p);
        ctx.save();
        self.shown = None;
        crate::fleet::apply_rules(&mut ctx.servers, &ctx.state);
    }

    fn ask_gpu(&mut self, i: usize, ctx: &mut Ctx) {
        let prof = self.prof(ctx);
        let Some(e) = prof.models.get(i) else { return };
        let (cur, _) = router::model_gpu(&ctx.state, &prof, &e.id).unwrap_or_default();
        let devs = &ctx.hw.devs;
        let mut rows: Vec<_> = devs
            .iter()
            .map(|d| {
                let free = trf!("{} · {}/{} MiB free", "{} · {}/{} MiB liberi", d.desc, d.free, d.total);
                vec![cell(d.name.clone()), sp(free, st(DIM))]
            })
            .collect();
        rows.push(vec![cell("auto"), sp(tr!("llama.cpp decides", "decide llama.cpp"), st(DIM))]);
        let several = tr!(
            "several, with their split (e.g. CUDA0,CUDA1 3,1)",
            "più GPU, con la ripartizione (es. CUDA0,CUDA1 3,1)"
        );
        rows.push(vec![cell("…"), sp(several, st(DIM))]);
        let sel = match cur.as_str() {
            "" => devs.len(),
            c => devs.iter().position(|d| d.name == c).unwrap_or(devs.len() + 1),
        };
        let head = [tr!("device", "dispositivo"), tr!("memory", "memoria")];
        ctx.ask("gpu", Modal::choose(&trf!("GPU of {}", "GPU di {}", e.id), &head, rows, sel));
    }

    /// Put entry `i` on `device` with split `ts`: written into the preset it runs with, taken at
    /// the router's next start.
    fn set_gpu(&mut self, ctx: &mut Ctx, prof: &Profile, i: usize, device: &str, ts: &str) {
        let id = prof.models[i].id.clone();
        match router::set_model_gpu(&mut ctx.state, prof, &id, device, ts) {
            Ok(name) => {
                ctx.save();
                self.shown = None;
                self.changed |= running(ctx, &self.name).is_some();
                let shared = preset::profiles_using(&ctx.state, Path::new(&prof.models[i].model), &name).len() > 1;
                let msg = if shared {
                    trf!(
                        "GPU written into preset «{name}», shared with other profiles",
                        "GPU scritta nel preset «{name}», condiviso con altri profili"
                    )
                } else {
                    trf!("GPU written into preset «{name}»", "GPU scritta nel preset «{name}»")
                };
                ctx.toast(msg, OK);
            }
            Err(e) => ctx.error(e),
        }
    }

    fn set_opt(&mut self, ctx: &mut Ctx, v: &str) {
        let f = &OPTS[self.opts.list.sel];
        let v = typed_value(v, f.default);
        if let Err(e) = preset::check(f.key, &v) {
            return ctx.error(e);
        }
        self.opts.done();
        let mut prof = self.prof(ctx);
        let mut o = router::opts(&prof);
        o.insert(f.key.into(), v);
        prof.opts = router::opts_diff(&o);
        self.put(ctx, prof);
    }

    fn edit_opt(&mut self, ctx: &mut Ctx) {
        let f = &OPTS[self.opts.list.sel];
        let cur = router::opts(&self.prof(ctx))[f.key].clone();
        match f.choices {
            Choices::List(c) => ctx.ask("opt", choices_modal(pick(f.label), c, &cur, tr!("(none)", "(nessuno)"))),
            _ => self.opts.edit_text(&cur),
        }
    }

    fn preview(&self, ctx: &Ctx) -> Vec<Line<'static>> {
        let prof = self.prof(ctx);
        let flags = ctx.hw.inst.as_ref().and_then(|i| preset::cached_flags(&installs::server(i)));
        match router::ini(&ctx.state, &prof, flags.as_deref()) {
            Ok(t) => t
                .lines()
                .map(|l| Line::from(sp(l.to_string(), st(if l.starts_with('[') { SLOT } else { FG }))))
                .collect(),
            Err(e) => vec![Line::from(sp(format!("✖ {e}"), st(ERR)))],
        }
    }
}

impl Screen for Editor {
    fn title(&self) -> String {
        self.name.clone()
    }

    fn resume(&mut self, ctx: &mut Ctx) {
        if let Some((model, before)) = self.restore.take() {
            match before {
                Some(name) => preset::select_preset(&mut ctx.state, &model, &name),
                None => {
                    ctx.state.preset_sel.remove(&ps(&model));
                }
            }
            ctx.save();
        }
        self.shown = None; // a preset may have changed
        // a model's preset edited while the router runs: it has the old one
        self.changed |= std::mem::take(&mut self.configuring) && running(ctx, &self.name).is_some();
    }

    fn keys(&self, ctx: &Ctx) -> Vec<Key> {
        if self.opts.editing.is_some() {
            return vec![
                (KeyCode::Enter, tr!("enter", "invio"), tr!("confirm", "conferma")),
                (KeyCode::Esc, "esc", tr!("cancel", "annulla")),
            ];
        }
        let mut k = vec![(
            KeyCode::Enter,
            tr!("enter", "invio"),
            if self.on_opts { tr!("edit", "modifica") } else { tr!("actions", "azioni") },
        )];
        if !self.on_opts {
            k.extend([
                (KeyCode::Char('n'), "n", tr!("add", "aggiungi")),
                (KeyCode::Char('p'), "p", "preset"),
                (KeyCode::Char('x'), "x", tr!("remove", "togli")),
            ]);
        }
        let up = running(ctx, &self.name).is_some();
        k.push(if up && self.changed {
            (KeyCode::Char('r'), "r", tr!("restart to apply", "riavvia per applicare"))
        } else if up {
            (KeyCode::Char('a'), "a", "dashboard")
        } else {
            (KeyCode::Char('a'), "a", tr!("start", "avvia"))
        });
        k.extend([
            (KeyCode::Char('i'), "i", "INI"),
            (KeyCode::Char('e'), "e", tr!("export", "esporta")),
            (KeyCode::Tab, "tab", if self.on_opts { tr!("models", "modelli") } else { tr!("options", "opzioni") }),
            (KeyCode::Char('?'), "?", tr!("help", "aiuto")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]);
        k
    }

    fn more_keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::Char('a'), "a", tr!("start (or its dashboard)", "avvia (o la sua dashboard)")),
            (KeyCode::Char('r'), "r", tr!("restart the running router", "riavvia il router attivo")),
            (KeyCode::Char('v'), "v", tr!("control room", "sala controllo")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let prof = self.prof(ctx);
        let o = router::opts(&prof);
        let install = ctx.hw.inst.as_ref().map_or("", |i| i.name.as_str());
        if self.shown.as_ref().is_none_or(|s| s.install != install) {
            self.shown = Some(self.show(ctx)); // after a change only: it reads the disk
        }
        let Some(shown) = self.shown.as_ref() else { return };
        let models_h = (prof.models.len() as u16 + 5).clamp(6, 14);
        let [info, models, opts, hint, cmd_area] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(models_h),
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(command_height(&shown.cmd, area.width, 4)),
        ])
        .areas(area);
        let free: u64 = ctx.hw.devs.iter().map(|d| d.free).sum::<u64>() << 20;
        let mut l1 = vec![
            sp(format!("http://{}:{}/v1", o["host"], o["port"]), bold(FG)),
            sp(
                trf!(
                    "  ·  {} · {} on disk",
                    "  ·  {} · {} su disco",
                    router::count(prof.models.len()),
                    size(shown.total)
                ),
                st(DIM),
            ),
        ];
        if free > 0 {
            l1.push(sp(trf!(" · {} of VRAM free", " · VRAM libera {}", size(free)), st(DIM)));
        }
        if let Some(s) = running(ctx, &self.name) {
            l1.push(if self.changed {
                sp(tr!("  ● running: r restarts it to apply", "  ● in esecuzione: r riavvia per applicare"), bold(WARN))
            } else {
                sp(trf!("  ● running (pid {})", "  ● in esecuzione (pid {})", s.pid), bold(OK))
            });
        }
        let l2 = sp(
            trf!(
                "up to {} models loaded together · the others load at their first request and unload the least used",
                "fino a {} modelli caricati insieme · gli altri si caricano alla prima richiesta e scaricano i meno usati",
                if o["models_max"] == "0" { "∞".into() } else { o["models_max"].clone() }
            ),
            st(DIM),
        );
        f.render_widget(Paragraph::new(vec![Line::from(l1), Line::from(l2)]), info);

        // models
        let title = tr!("models", "modelli");
        let blk = if self.on_opts { panel(title, DIM) } else { lit(title, SIDE) };
        let inner = blk.inner(models);
        f.render_widget(blk, models);
        let mut rows = shown.rows.clone();
        rows.push(vec![sp(tr!("+ add a model…", "+ aggiungi modello…"), st(CYAN))]);
        let head = [
            "id",
            "file",
            "preset",
            tr!("rules", "regole"),
            "GPU",
            tr!("loads", "carica"),
            tr!("use", "uso"),
            tr!("context", "contesto"),
            tr!("size", "dimensione"),
        ];
        self.models.draw(f, inner, &head, rows, ctx);

        // router options
        let blk = if self.on_opts { lit("router", SIDE) } else { panel("router", DIM) };
        let inner = blk.inner(opts);
        f.render_widget(blk, opts);
        let rows = OPTS
            .iter()
            .map(|fl| {
                let v = &o[fl.key];
                let shown = match (fl.key, v.is_empty()) {
                    ("api_key", _) => keys_summary(v),
                    (_, true) => "—".into(),
                    _ => v.clone(),
                };
                let style = if *v != fl.default { bold(FG) } else { st(DIM) };
                vec![sp(fl.sec, st(opt_color(fl.sec))), cell(pick(fl.label)), sp(shown, style)]
            })
            .collect();
        let head = [tr!("section", "sezione"), tr!("option", "opzione"), tr!("value", "valore")];
        self.opts.draw(f, inner, &head, rows, ctx);
        let sel = &OPTS[self.opts.list.sel];
        let note = if self.opts.editing.is_some() {
            OptionTable::hint(sel.default)
        } else if self.on_opts && sel.sec == "agent" {
            sp(
                tr!(
                    "tools and MCP are for the router's Web UI: they act on your computer, keep it on 127.0.0.1",
                    "tool e MCP valgono per la Web UI del router: agiscono sul tuo computer, tienilo su 127.0.0.1"
                ),
                st(WARN),
            )
        } else if self.on_opts {
            let short = crate::help::of(sel.key).map_or("", |h| h.0);
            sp(trf!("{short} · ? explanation", "{short} · ? spiegazione"), st(FG))
        } else {
            sp(
                tr!(
                    "enter: pin, unload when idle, GPU · p: the model's preset · i: the INI file llama-server gets",
                    "invio: pin, scarica se inattivo, GPU · p: il preset del modello · i: il file INI per llama-server"
                ),
                st(DIM),
            )
        };
        f.render_widget(Paragraph::new(note), hint);
        command_panel(f, cmd_area, tr!("command", "comando"), &shown.cmd);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if let Ev::Answer(tag, a) = ev {
            return self.answer(tag, a, ctx);
        }
        if self.opts.editing.is_some() {
            match self.opts.on(ev) {
                Some(Opt::Submit(v)) => self.set_opt(ctx, &v),
                Some(Opt::Open(_)) => self.edit_opt(ctx),
                Some(Opt::Pass) => return Act::Pass,
                Some(Opt::Done) => {}
                None => return self.on(ev, ctx), // a click elsewhere ended the edit: what did it click?
            }
            return Act::None;
        }
        // the mouse picks the list under it; keys go to the focused one
        let mouse = matches!(ev, Ev::Mouse(_));
        if mouse || !self.on_opts {
            match self.models.on(ev) {
                Some(Hit::Open(i)) => {
                    self.on_opts = false;
                    self.actions(i, ctx);
                    return Act::None;
                }
                Some(Hit::Moved) => {
                    self.on_opts = false;
                    return Act::None;
                }
                None => {}
            }
        }
        if mouse || self.on_opts {
            match self.opts.on(ev) {
                Some(Opt::Open(_)) if OPTS[self.opts.list.sel].key == "api_key" => {
                    self.on_opts = true;
                    return Act::Push(Box::new(ApiKeys::new(KeyScope::Profile(self.name.clone()))));
                }
                Some(Opt::Open(_)) => {
                    self.on_opts = true;
                    self.edit_opt(ctx);
                    return Act::None;
                }
                Some(Opt::Done) => {
                    self.on_opts = true;
                    return Act::None;
                }
                _ => {}
            }
        }
        let n = self.prof(ctx).models.len();
        let sel = self.models.sel;
        match key(ev) {
            Some(KeyCode::Char('?')) if self.on_opts => {
                let f = &OPTS[self.opts.list.sel];
                ctx.ask("info", Modal::info(pick(f.label), CYAN, super::config::explain(f)));
            }
            Some(KeyCode::Tab | KeyCode::BackTab) => self.on_opts = !self.on_opts,
            Some(KeyCode::Char('n')) => self.add(ctx),
            Some(KeyCode::Char('p')) if sel < n => return self.configure(sel, ctx),
            Some(KeyCode::Char('x')) if !self.on_opts && sel < n => self.ask_remove(sel, ctx),
            Some(KeyCode::Char('a')) => return launched(ctx, &self.name),
            Some(KeyCode::Char('r')) if running(ctx, &self.name).is_some() => {
                let q = trf!(
                    "restart the router «{}» to apply the changes? (its models reload, requests in progress stop)",
                    "riavvio il router «{}» per applicare le modifiche? (i modelli si ricaricano, le richieste in corso si interrompono)",
                    self.name
                );
                ctx.ask("restart", Modal::ask(&q, false));
            }
            Some(KeyCode::Char('i')) => {
                let title = trf!(
                    "INI for llama-server · {}",
                    "INI per llama-server · {}",
                    short(&ps(&router::ini_path(&self.name)))
                );
                ctx.ask("info", Modal::info(&title, SLOT, self.preview(ctx)));
            }
            Some(KeyCode::Char('v')) => return Act::Push(Box::new(super::dashboard::Servers::new())),
            Some(KeyCode::Char('e')) => return Act::Push(Box::new(agent::Export::new(ctx, &self.name))),
            _ => return Act::Pass,
        }
        Act::None
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if !std::mem::replace(&mut self.refreshed, true) {
            ctx.refresh_devices(); // the free VRAM it shows, with the servers running now (B19)
        }
        Act::None
    }
}

/// A model's rules in a cell, as the control room shows them: "pin", "15m", "pin · 15m", "—".
fn rule_text(r: &router::Rule) -> String {
    let mut parts = vec![];
    if r.pin {
        parts.push("pin".to_string());
    }
    if let Some(m) = r.ttl_min {
        parts.push(format!("{m}m"));
    }
    if parts.is_empty() { "—".into() } else { parts.join(" · ") }
}

/// A model's GPUs in a cell: "auto", "CUDA1", "CUDA0,CUDA1 3,1".
fn gpu_text(device: &str, ts: &str) -> String {
    match (device, ts) {
        ("", _) => "auto".into(),
        (d, "") => d.into(),
        (d, t) => format!("{d} {t}"),
    }
}

// -- the running router ------------------------------------------------------------------------

/// A running router: its models (enter loads or unloads one, a test prompt to one), its log. The
/// keys it shares with a single server's dashboard are `ServerView`'s; ↑↓ move the model list.
pub struct RouterLive {
    view: ServerView,
    list: List,
    job: Option<Task<Result<String, String>>>,
    target: String, // the model the open unload question is about
    /// (id, usage) of this computer's profile: read in the background (the presets come from the
    /// disk); None = not read yet
    profile: Option<Vec<(String, String)>>,
    profile_task: Option<Task<Vec<(String, String)>>>,
}

impl RouterLive {
    pub fn attach(id: u64) -> Self {
        Self::named(id, "")
    }

    pub fn of(s: &Server) -> Self {
        Self::named(s.id, s.dash.alias())
    }

    fn named(id: u64, name: &str) -> Self {
        let mut view = ServerView::new(id, name);
        view.log.arrows = false; // they move the list of models
        // only enter loads or unloads: a digit or a second click on a row just selects it
        let mut list = List::new(0);
        list.enter_only = true;
        Self { view, list, job: None, target: String::new(), profile: None, profile_task: None }
    }

    /// (id, state, usage) of each model: the profile's order, then any other the router lists.
    fn rows(&self, ctx: &Ctx, s: &Server) -> Vec<(String, String, String)> {
        // (id, usage) in the profile's order: this computer's profile, or what the router's host said
        let profile: Vec<(String, String)> = match (s.host(), &self.profile) {
            (Some(_), _) => s.served().iter().map(|m| (m.id.clone(), m.usage.clone())).collect(),
            (None, Some(p)) => p.clone(),
            // until the presets are read: the ids, their use not known yet
            (None, None) => ctx
                .state
                .routers
                .get(s.dash.alias())
                .map_or(vec![], |p| p.models.iter().map(|e| (e.id.clone(), String::new())).collect()),
        };
        let up = s.running(); // down: the last poll's states no longer hold
        let st_of = |id: &str| s.dash.m.models.iter().find(|m| m.id == id).filter(|_| up);
        let none = if up { "…" } else { "down" };
        let mut out: Vec<(String, String, String)> = profile
            .into_iter()
            .map(|(id, usage)| {
                let state =
                    st_of(&id).map_or(none.into(), |m| if m.failed { "failed".into() } else { m.state.clone() });
                (id, state, usage)
            })
            .collect();
        for m in s.dash.m.models.iter().filter(|_| up) {
            if !out.iter().any(|r| r.0 == m.id) {
                out.push((m.id.clone(), m.state.clone(), "chat".into()));
            }
        }
        out
    }

    /// (id, usage) of profile `name`'s models: their presets read the disk (in a task).
    fn profile(state: &State, name: &str) -> Vec<(String, String)> {
        let prof = state.routers.get(name).cloned().unwrap_or_default();
        let usage = |e: &Entry| router::entry_preset(state, e)["usage"].clone();
        prof.models.iter().map(|e| (e.id.clone(), usage(e))).collect()
    }

    /// Requests model `id` is serving now.
    fn serving(s: &Server, id: &str) -> f64 {
        let m = s.dash.m.models.iter().find(|m| m.id == id);
        m.and_then(|m| m.prom.get("requests_processing").copied()).unwrap_or(0.0)
    }

    fn toggle(&mut self, id: String, unload: bool, ctx: &Ctx) {
        let Some(s) = self.view.server(ctx) else { return };
        // through the router's supervisor: an unload asked here is no eviction, a pin doesn't undo it
        let control = s.control();
        self.job = Some(Task::once(move || {
            let r = if unload { control.unload(&id) } else { control.load(&id) };
            r.map(|()| {
                let done =
                    if unload { tr!("unloaded", "scaricato") } else { tr!("loading started", "caricamento avviato") };
                format!("{id}: {done}")
            })
        }));
    }
}

impl Screen for RouterLive {
    fn title(&self) -> String {
        if self.view.name.is_empty() { "router".into() } else { trf!("{} · router", "{} · router", self.view.name) }
    }

    fn keys(&self, ctx: &Ctx) -> Vec<Key> {
        let running = self.view.server(ctx).is_some_and(|s| s.running());
        let mut own = vec![];
        if running {
            own.push((KeyCode::Enter, tr!("enter", "invio"), tr!("load/unload", "carica/scarica")));
        }
        own.push((KeyCode::Char('e'), "e", tr!("export", "esporta")));
        self.view.keys(ctx, own)
    }

    fn more_keys(&self, ctx: &Ctx) -> Vec<Key> {
        let mut k = vec![(KeyCode::Up, "↑↓", tr!("pick a model", "scegli un modello"))];
        k.extend(self.view.more_keys(ctx));
        k
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let Some(s) = self.view.server(ctx) else { return };
        let d = &s.dash;
        let rows = self.rows(ctx, s);
        let list_h = (rows.len() as u16 + 4).clamp(5, 12);
        let [info, models, log] =
            Layout::vertical([Constraint::Length(3), Constraint::Length(list_h), Constraint::Min(5)]).areas(area);
        let (state, tone) = d.state();
        let color = tone_color(tone);
        let loaded = rows.iter().filter(|r| r.1 == "loaded").count();
        let gpu = |g: &crate::gpu::Gpu| {
            let load = g.load();
            let memory = format!("{} {}/{} MiB", g.name, g.used, g.total);
            if load.is_empty() { memory } else { format!("{memory} {load}") }
        };
        let gpus: Vec<String> = d.m.gpus.iter().map(gpu).collect();
        let total: f64 = d.model_tps.values().sum();
        let mut top = vec![
            sp(format!("● {state}"), bold(color)),
            sp(format!("   {}", d.alias()), bold(WOOL)),
            sp(format!("   http://{}/v1", d.endpoint()), st(DIM)),
            sp("   uptime ", st(DIM)),
            sp(hms(d.uptime()), st(FG)),
            sp(format!("   gen {total:.1} tok/s"), st(SLOT)),
        ];
        top.extend(quit_note(s));
        let lines = vec![
            // like the single server's: the state first, the name, where it answers
            Line::from(top),
            Line::from(sp(
                trf!(
                    "{loaded}/{} models loaded · pid {} · {}",
                    "{loaded}/{} modelli caricati · pid {} · {}",
                    rows.len(),
                    s.pid,
                    gpus.join(" · ")
                ),
                st(DIM),
            )),
            Line::from(sp(
                tr!(
                    "in the log each model's lines carry its id · enter on a model: load or unload",
                    "nel log le righe di ogni modello portano il suo id · invio sul modello: carica o scarica"
                ),
                st(DIM),
            )),
        ];
        f.render_widget(Paragraph::new(lines), info);
        let blk = panel(tr!("models", "modelli"), SLOT);
        let inner = blk.inner(models);
        f.render_widget(blk, models);
        let table = rows
            .iter()
            .map(|(id, state, usage)| {
                let (label, style) = match state.as_str() {
                    "loaded" => (tr!("● loaded", "● caricato").to_string(), bold(OK)),
                    "loading" => (format!("{} {}", spinner(), tr!("loading", "caricamento")), bold(WARN)),
                    "unloaded" => (tr!("○ on request", "○ a richiesta").into(), st(DIM)),
                    "sleeping" => (tr!("☾ asleep", "☾ sospeso").into(), st(CYAN)),
                    "downloading" => (format!("{} download", spinner()), st(WARN)),
                    "down" => (tr!("— down", "— fermo").into(), st(DIM)),
                    "failed" => {
                        let code = d.m.models.iter().find(|m| m.id == *id).and_then(|m| m.exit);
                        let code = code.map_or(String::new(), |c| trf!(" (code {c})", " (codice {c})"));
                        (trf!("✖ failed{code}", "✖ fallito{code}"), bold(ERR))
                    }
                    s => (s.to_string(), st(DIM)),
                };
                let status = d.m.models.iter().find(|m| m.id == *id);
                let prom = status.map(|m| m.prom.clone()).unwrap_or_default();
                let p = |k: &str| prom.get(k).copied();
                // what it took once loaded, as the router measured it (with --models-memory-margin)
                let mem = status.and_then(|m| m.memory.as_ref()).and_then(|m| m.effective.as_ref());
                vec![
                    sp(id.clone(), bold(FG)),
                    sp(label, style),
                    cell(usage.clone()),
                    cell(p("requests_processing").map_or("—".into(), |v| format!("{v:.0}"))),
                    cell(d.model_tps.get(id).map_or("—".into(), |v| format!("{v:.1}"))),
                    cell(p("tokens_predicted_total").map_or("—".into(), |v| format!("{v:.0}"))),
                    sp(mem.map_or("—".into(), |m| size(m.bytes())), st(DIM)),
                ]
            })
            .collect();
        let head = [
            "id",
            tr!("state", "stato"),
            tr!("use", "uso"),
            tr!("running", "in corso"),
            "gen tok/s",
            tr!("tokens generated", "token generati"),
            tr!("memory", "memoria"),
        ];
        self.list.draw(f, inner, &head, table, ctx);
        let [log, extra] = if self.view.test.is_some() {
            Layout::horizontal([Constraint::Fill(1); 2]).areas(log)
        } else {
            [log, Rect::default()]
        };
        self.view.draw_log(f, log, ctx);
        if let Some(t) = &self.view.test {
            t.draw(f, extra);
        }
        if self.job.is_some() {
            let r = Rect {
                y: models.bottom().saturating_sub(1),
                height: 1,
                x: models.x + 2,
                width: models.width.saturating_sub(4),
            };
            let msg = trf!(" {} asking the router… ", " {} richiesta al router… ", spinner());
            f.render_widget(Paragraph::new(sp(msg, bold(WARN))), r);
        }
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        let Some(i) = self.view.idx(ctx) else { return Act::Pop };
        let rows = self.rows(ctx, &ctx.servers[i]);
        let cur = rows.get(self.list.sel).cloned();
        match ev {
            Ev::Answer("prompt", Answer::Text(t)) if !t.is_empty() => {
                if let Some((id, ..)) = &cur {
                    self.view.test = Some(Test::start(&ctx.servers[i], id, t.clone()));
                }
                return Act::None;
            }
            Ev::Answer("unload", Answer::Yes) => {
                let id = std::mem::take(&mut self.target);
                self.toggle(id, true, ctx);
                return Act::None;
            }
            _ => {}
        }
        if let Some(a) = self.view.on(ev, ctx) {
            return a;
        }
        let running = ctx.servers[i].running();
        if let Some(hit) = self.list.on(ev) {
            if let Hit::Open(k) = hit
                && running
                && self.job.is_none()
                && let Some((id, state, _)) = rows.get(k).cloned()
            {
                let unload = matches!(state.as_str(), "loaded" | "loading" | "sleeping");
                let busy = Self::serving(&ctx.servers[i], &id);
                if unload && busy > 0.0 {
                    let q = trf!(
                        "{id} is serving {busy:.0} requests: unload it anyway?",
                        "{id} sta servendo {busy:.0} richieste: lo scarico lo stesso?"
                    );
                    self.target = id;
                    ctx.ask("unload", Modal::ask(&q, false));
                } else {
                    self.toggle(id, unload, ctx);
                }
            }
            return Act::None;
        }
        let s = &ctx.servers[i];
        let (base, api_key) = (s.base.clone(), s.api_key.clone());
        match key(ev) {
            Some(KeyCode::Char('t')) if running => match cur {
                // "": its use isn't read yet, chat is the common one
                Some((id, _, usage)) if usage == "chat" || usage.is_empty() => ctx.ask(
                    "prompt",
                    Modal::prompt(
                        &trf!("test prompt · {id}", "prompt di prova · {id}"),
                        tr!("streamed answer beside the log", "risposta in streaming accanto al log"),
                        "",
                    ),
                ),
                Some((id, _, usage)) => {
                    let m = recipes::Served { id, file: String::new(), ctx: 0, vision: false, usage };
                    self.job = Some(Task::once(move || recipes::test(&base, &api_key, &m)));
                }
                None => {}
            },
            Some(KeyCode::Char('e')) if s.host().is_some() => {
                let id = s.id;
                return Act::Push(Box::new(agent::Export::remote(ctx, id)));
            }
            Some(KeyCode::Char('e')) => {
                let name = s.dash.alias().to_string();
                return Act::Push(Box::new(agent::Export::new(ctx, &name)));
            }
            _ if matches!(ev, Ev::Answer(..)) => {}
            _ => return Act::Pass,
        }
        Act::None
    }

    fn resume(&mut self, _ctx: &mut Ctx) {
        (self.profile, self.profile_task) = (None, None); // its presets may have changed meanwhile
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if let Some(p) = answer(&mut self.profile_task) {
            self.profile = Some(p);
        }
        if self.profile.is_none()
            && self.profile_task.is_none()
            && let Some(s) = self.view.server(ctx).filter(|s| s.host().is_none())
        {
            let (state, name) = (ctx.state.clone(), s.dash.alias().to_string());
            self.profile_task = Some(Task::once(move || Self::profile(&state, &name)));
        }
        match answer(&mut self.job) {
            Some(Ok(m)) => ctx.toast(format!("✓ {m}"), OK),
            Some(Err(e)) => ctx.error(e),
            None => {}
        }
        self.view.tick(ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::models::kit::Kit;
    use crate::tui::tests::ctx;

    #[test]
    fn a_profile_shows_and_edits_its_models_rules_and_keys() {
        // outside the model folders: other tests' model lists stay as they expect
        let m = std::env::temp_dir().join(format!("corral-rules-{}", std::process::id())).join("Ruled-Q4_K_M.gguf");
        std::fs::create_dir_all(m.parent().unwrap()).unwrap();
        std::fs::write(&m, b"GGUF ruled").unwrap();
        let mut c = ctx();
        let entry = Entry { id: "ruled".into(), model: ps(&m), preset: String::new(), startup: false };
        c.state.routers.insert("regole".into(), Profile { models: vec![entry], ..Profile::default() });
        let mut h = Kit::new(Box::new(Editor::new("regole")), c);
        let rule = |h: &Kit| h.app.ctx.state.routers["regole"].rules.get("ruled").cloned().unwrap_or_default();
        let open = |h: &mut Kit| {
            h.key(KeyCode::Home).key(KeyCode::Enter);
            assert!(h.modal_open(), "{}", h.draw());
        };
        open(&mut h);
        h.typed("5"); // pin
        assert!(rule(&h).pin);
        open(&mut h);
        h.typed("6").typed("15").key(KeyCode::Enter); // unloaded after 15 idle minutes
        assert_eq!(rule(&h), router::Rule { pin: true, ttl_min: Some(15) });
        open(&mut h);
        h.typed("6").ctrl('u').typed("tanti").key(KeyCode::Enter);
        assert!(h.toasts().iter().any(|t| t.contains("non è un numero di minuti")), "{:?}", h.toasts());
        open(&mut h);
        h.typed("7").typed("1"); // its GPU: the first one
        let prof = h.app.ctx.state.routers["regole"].clone();
        assert_eq!(router::model_gpu(&h.app.ctx.state, &prof, "ruled"), Some(("Vulkan0".into(), String::new())));
        let screen = h.draw();
        assert!(screen.contains("pin · 15m") && screen.contains("Vulkan0"), "{screen}");
        open(&mut h);
        h.typed("7").typed("3").ctrl('u').typed("Vulkan0,Vulkan1 3,1").key(KeyCode::Enter); // several
        let prof = h.app.ctx.state.routers["regole"].clone();
        assert_eq!(router::model_gpu(&h.app.ctx.state, &prof, "ruled").unwrap().1, "3,1");
        open(&mut h);
        h.typed("5"); // unpinned: the rule keeps its ttl
        assert_eq!(rule(&h), router::Rule { pin: false, ttl_min: Some(15) });
        // the router's keys: from its options
        h.key(KeyCode::Tab).select("API key (generale").key(KeyCode::Enter);
        assert_eq!(h.title(), "API key · profilo regole", "{}", h.draw());
        h.key(KeyCode::Char('n')).typed("open-webui").key(KeyCode::Enter);
        let keys = router::keys(&h.app.ctx.state.routers["regole"]);
        assert_eq!(keys.clients[0].0, "open-webui");
        h.key(KeyCode::Esc);
        assert!(h.draw().contains("1 client"), "{}", h.draw());
        let _ = std::fs::remove_dir_all(m.parent().unwrap());
    }
}
