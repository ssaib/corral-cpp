//! Preset editor for one model (inline edits, choice lists, memory estimate) and the launch.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};

use super::dashboard;
use super::widgets::*;
use super::{Act, Answer, Ctx, Ev, Key, Screen, Task};
use crate::common::*;
use crate::lang::pick;
use crate::models::draft::{self, Candidate};
use crate::preset::{self, Choices, FIELDS, Fit, Flags, Gguf, Keys, OT_PRESETS};
use crate::remote::{self, RpcLink};
use crate::server::{self, Launch, Server};
use crate::{bench, help, installs};

fn sec_color(sec: &str) -> u32 {
    match sec {
        "base" => SIDE,
        "memoria" => LOAD,
        "server" => SLOT,
        "sampling" => SRV,
        "template" => WARN,
        "moe" => CYAN,
        "draft" => SIDE,
        _ => DIM,
    }
}

pub struct Config {
    model: PathBuf,
    pname: String, // the preset being edited (the model's selected one)
    preset: Preset,
    defaults: Preset,
    size: u64,
    table: OptionTable,
    near: Vec<PathBuf>, // mmproj files next to the model
    est: Option<Task<Result<Fit, String>>>,
    fitted: String,
    gguf: Option<Gguf>,
    adv: bool,           // advanced rows shown
    picks: Vec<PathBuf>, // files offered by the open file chooser
    hosts: Vec<String>,  // hosts offered by the open RPC chooser
    shown: Option<Shown>,
    changed: bool,                                 // edited while the model runs: a restart applies it
    refreshed: bool,                               // the free VRAM read again for this visit
    drafts: Option<Task<(Vec<Candidate>, usize)>>, // the draft chooser's models, being found
    specs: Option<Task<Vec<String>>>,              // the build's --spec-type values, being read
    spec_types: Option<Vec<String>>,               // … once read
    spec_rows: Vec<String>,                        // values offered by the open --spec-type chooser
    loras: Option<Task<Vec<PathBuf>>>,             // the LoRA chooser's files, being found
    /// the field (index in FIELDS) the open chooser is for: its answer may come after the cursor moved
    asking: usize,
}

/// What the screen shows that is worked out from the preset (and asks the disk): made again
/// after a change, not at every frame.
struct Shown {
    install: String, // the install the command is for
    cmd: String,
    missing: Vec<&'static str>, // path fields whose file doesn't exist
}

fn is_lora(p: &Path) -> bool {
    fname(&ps(p)).to_lowercase().contains("lora")
}

impl Config {
    pub fn new(ctx: &Ctx, model: &Path, mmproj: Option<PathBuf>) -> Self {
        let mut preset = preset::get_preset(&ctx.state, model);
        if let Some(m) = mmproj {
            preset.insert("mmproj".into(), ps(&m));
        }
        if let Some(i) = &ctx.hw.inst {
            let srv = installs::server(i);
            thread::spawn(move || preset::supported_flags(&srv)); // warm the cache for draw()
        }
        let mut c = Self {
            model: model.into(),
            pname: preset::preset_name(&ctx.state, model),
            preset,
            defaults: preset::defaults(model),
            size: preset::model_size(model),
            table: OptionTable::default(),
            near: preset::mmprojs_near(model),
            est: None,
            fitted: String::new(),
            gguf: preset::gguf_info(model),
            adv: false,
            picks: vec![],
            hosts: vec![],
            shown: None,
            changed: false,
            refreshed: false,
            drafts: None,
            specs: None,
            spec_types: None,
            spec_rows: vec![],
            loras: None,
            asking: 0,
        };
        c.table.list.set_len(c.rows().len());
        c
    }

    /// Table rows: field indices, None = the show/hide row for the advanced ones.
    fn rows(&self) -> Vec<Option<usize>> {
        let mut v: Vec<Option<usize>> = (0..FIELDS.len()).filter(|&i| !self.hidden(i)).map(Some).collect();
        v.insert(v.len() - 1, None); // before "extra"
        v
    }

    /// Collapsed: "avanzate", and "moe" for a model the GGUF header says is dense.
    fn hidden(&self, i: usize) -> bool {
        let dense = self.gguf.as_ref().is_some_and(|g| g.experts == 0);
        !self.adv && (FIELDS[i].sec == "avanzate" || (FIELDS[i].sec == "moe" && dense))
    }

    fn field(&self) -> Option<usize> {
        self.rows().get(self.table.list.sel).copied().flatten()
    }

    fn toggle(&mut self) {
        let cur = self.rows().get(self.table.list.sel).copied().flatten();
        self.adv = !self.adv;
        let rows = self.rows();
        self.table.list.set_len(rows.len());
        self.table.list.sel =
            rows.iter().position(|r| r.is_some() && *r == cur).or(rows.iter().position(Option::is_none)).unwrap_or(0);
    }

    fn flags(ctx: &Ctx) -> Option<Arc<Flags>> {
        ctx.hw.inst.as_ref().and_then(|i| preset::cached_flags(&installs::server(i)))
    }

    /// File chooser for a path field: `files`, "none", "path…".
    fn choose_file(&mut self, ctx: &mut Ctx, title: &str, files: Vec<PathBuf>, cur: &str) {
        let mut rows: Vec<_> = files
            .iter()
            .map(|p| vec![cell(fname(&ps(p)).to_string()), sp(size(preset::model_size(p)), st(DIM))])
            .collect();
        if files.is_empty() {
            rows.push(vec![
                sp(
                    tr!("(no files found in the model folders)", "(nessun file trovato nelle cartelle modelli)"),
                    st(DIM),
                ),
                cell(""),
            ]);
        }
        rows.push(vec![sp(tr!("none", "nessuno"), st(DIM)), cell("")]);
        rows.push(vec![sp(tr!("path…", "percorso…"), st(DIM)), cell("")]);
        let off = usize::from(files.is_empty());
        let sel = files.iter().position(|p| ps(p) == cur).unwrap_or(files.len() + off);
        self.picks = files;
        ctx.ask("file", Modal::choose(title, &["file", tr!("size", "dimensione")], rows, sel));
    }

    fn set(&mut self, ctx: &mut Ctx, key: &str, v: String) {
        self.preset.insert(key.into(), v);
        self.store(ctx);
    }

    fn store(&mut self, ctx: &mut Ctx) {
        if let Err(e) = preset::put_preset(&mut ctx.state, &self.model, &self.preset) {
            ctx.error(e);
        }
        self.shown = None;
        self.changed |= self.running_this(ctx).is_some();
    }

    /// This model's server running here with the preset being edited (or one that didn't record its
    /// preset: a restart runs the selected one, which is this): what `r` restarts to apply the edits.
    fn running_this<'a>(&self, ctx: &'a Ctx) -> Option<&'a Server> {
        running_copy(ctx, &self.model).filter(|s| s.preset().is_empty() || s.preset() == self.pname)
    }

    fn show(&self, ctx: &Ctx) -> Shown {
        let mut cmd = match &ctx.hw.inst {
            Some(i) => shell_join(&preset::build_cmd(&installs::server(i), &self.model, &self.preset, None)),
            None => "—".into(),
        };
        let hosts = preset::rpc_hosts(&self.preset);
        if !hosts.is_empty() {
            cmd += &trf!(" --rpc <tunnels to {}>", " --rpc <tunnel verso {}>", hosts.join(", ")); // added at launch
        }
        let missing = ["mmproj", "draft", "lora"]
            .into_iter()
            .filter(|k| !self.preset[*k].is_empty() && !Path::new(&self.preset[*k]).exists())
            .collect();
        let install = ctx.hw.inst.as_ref().map_or(String::new(), |i| i.name.clone());
        let keys = Keys::parse(&self.preset["api_key"]);
        Shown { install, cmd: masked(&cmd, &keys.all()), missing }
    }

    fn edit(&mut self, row: usize, ctx: &mut Ctx) {
        let Some(i) = self.rows()[row] else { return self.toggle() };
        let f = &FIELDS[i];
        if !preset::supported(f, Self::flags(ctx).as_deref()) {
            let msg = trf!(
                "{}: not supported by this llama.cpp build ({})",
                "{}: non supportato da questa build di llama.cpp ({})",
                pick(f.label),
                ctx.hw.version
            );
            return ctx.toast(msg, WARN);
        }
        let cur = self.preset[f.key].clone();
        self.asking = i;
        if f.key == "spec_type" {
            return self.find_spec_types(ctx);
        }
        match f.choices {
            Choices::Free => self.table.edit_text(&cur),
            Choices::List(choices) => ctx
                .ask("list", choices_modal(pick(f.label), choices, &cur, tr!("(server default)", "(default server)"))),
            Choices::Mmproj => self.choose_file(ctx, pick(f.label), self.near.clone(), &cur),
            Choices::Model => self.find_drafts(ctx),
            Choices::Lora => self.find_loras(ctx),
            Choices::Ot => {
                let mut rows: Vec<_> = OT_PRESETS.iter().map(|(v, d)| vec![cell(pick(*d)), sp(*v, st(DIM))]).collect();
                rows.push(vec![sp(tr!("none", "nessuno"), st(DIM)), cell("")]);
                let custom = tr!("pattern=buffer, separated by commas", "pattern=buffer, separati da virgola");
                rows.push(vec![sp(tr!("custom…", "personalizzato…"), st(DIM)), cell(custom)]);
                let sel = OT_PRESETS.iter().position(|(v, _)| *v == cur).unwrap_or(if cur.is_empty() {
                    OT_PRESETS.len()
                } else {
                    OT_PRESETS.len() + 1
                });
                ctx.ask("ot", Modal::choose(pick(f.label), &["preset", tr!("value", "valore")], rows, sel));
            }
            Choices::Device => {
                let devs = &ctx.hw.devs;
                let mut rows: Vec<_> = devs
                    .iter()
                    .map(|d| {
                        vec![
                            cell(d.name.clone()),
                            sp(trf!("{} · {}/{} MiB free", "{} · {}/{} MiB liberi", d.desc, d.free, d.total), st(DIM)),
                        ]
                    })
                    .collect();
                rows.push(vec![cell("auto"), sp(tr!("all devices", "tutti i dispositivi"), st(DIM))]);
                rows.push(vec![cell("none"), sp(tr!("CPU only", "solo CPU"), st(DIM))]);
                let several = tr!("several devices (e.g. Vulkan0,Vulkan1)", "più dispositivi (es. Vulkan0,Vulkan1)");
                rows.push(vec![cell("…"), sp(several, st(DIM))]);
                let sel = match cur.as_str() {
                    "" => devs.len(),
                    "none" => devs.len() + 1,
                    c => devs.iter().position(|d| d.name == c).unwrap_or(devs.len() + 2),
                };
                let head = [tr!("device", "dispositivo"), tr!("memory", "memoria")];
                ctx.ask("device", Modal::choose(tr!("devices", "dispositivi"), &head, rows, sel));
            }
            Choices::Hosts => {
                let hosts = remote::config_hosts();
                let lend = || {
                    sp(
                        tr!(
                            "lends its GPUs (needs Corral there: remote hosts)",
                            "presta le sue GPU (serve Corral lì: host remoti)"
                        ),
                        st(DIM),
                    )
                };
                let mut rows: Vec<_> = hosts.iter().map(|h| vec![cell(h.clone()), lend()]).collect();
                let only_here = tr!("only this computer's GPUs", "solo le GPU di questo computer");
                rows.push(vec![cell(tr!("none", "nessuno")), sp(only_here, st(DIM))]);
                rows.push(vec![
                    cell("…"),
                    sp(tr!("several hosts, separated by commas", "più host, separati da virgola"), st(DIM)),
                ]);
                let sel = match cur.as_str() {
                    "" => hosts.len(),
                    c => hosts.iter().position(|h| h == c).unwrap_or(hosts.len() + 1),
                };
                self.hosts = hosts;
                ctx.ask(
                    "rpc",
                    Modal::choose(tr!("other hosts' GPUs (RPC)", "GPU di altri host (RPC)"), &["host", ""], rows, sel),
                );
            }
        }
    }

    /// The draft chooser first reads the local models' tokenizers (in the background).
    fn find_drafts(&mut self, ctx: &mut Ctx) {
        if self.drafts.is_some() {
            return;
        }
        let (state, model) = (ctx.state.clone(), self.model.clone());
        self.drafts = Some(Task::once(move || {
            let all: Vec<PathBuf> =
                crate::models::all_paths(&state).into_iter().filter(|p| *p != model && !is_lora(p)).collect();
            let found = draft::candidates(&model, &all);
            let others = all.len() - found.len();
            (found, others)
        }));
    }

    /// The LoRA chooser first finds the LoRA files among the local models (in the background: the
    /// folders and caches can be slow to walk).
    fn find_loras(&mut self, ctx: &mut Ctx) {
        if self.loras.is_some() {
            return;
        }
        let state = ctx.state.clone();
        self.loras =
            Some(Task::once(move || crate::models::all_paths(&state).into_iter().filter(|p| is_lora(p)).collect()));
    }

    /// The models that can draft for this one (same tokenizer, much smaller), best first.
    fn choose_draft(&mut self, ctx: &mut Ctx, found: Vec<Candidate>, others: usize) {
        let cur = self.preset["draft"].clone();
        let mut rows: Vec<_> = found
            .iter()
            .map(|c| {
                let share = trf!("{:.0}% of the size", "{:.0}% della dimensione", c.share * 100.0);
                let note = if c.same_family {
                    sp(trf!("● {share} · same family", "● {share} · stessa famiglia"), st(OK))
                } else {
                    sp(trf!("{share} · other family", "{share} · altra famiglia"), st(DIM))
                };
                vec![cell(fname(&ps(&c.path)).to_string()), sp(size(c.size), st(DIM)), note]
            })
            .collect();
        if found.is_empty() {
            let none = tr!(
                "(no compatible model: same tokenizer, at most a quarter of the size)",
                "(nessun modello compatibile: stesso tokenizer, al più un quarto della dimensione)"
            );
            rows.push(vec![sp(none, st(DIM)), cell(""), cell("")]);
        }
        rows.push(vec![sp(tr!("none", "nessuno"), st(DIM)), cell(""), cell("")]);
        rows.push(vec![sp(tr!("path…", "percorso…"), st(DIM)), cell(""), cell("")]);
        let off = usize::from(found.is_empty());
        // nothing chosen yet: the best one
        let fallback = if cur.is_empty() && !found.is_empty() { 0 } else { found.len() + off };
        let sel = found.iter().position(|c| ps(&c.path) == cur).unwrap_or(fallback);
        self.picks = found.into_iter().map(|c| c.path).collect();
        let mut body = vec![];
        if others > 0 {
            body.push(Line::from(sp(
                trf!(
                    "{others} other local models have another tokenizer or are too big to help",
                    "altri {others} modelli locali hanno un altro tokenizer o sono troppo grandi per aiutare"
                ),
                st(DIM),
            )));
        }
        let title = tr!("draft model · compatible ones", "modello draft · quelli compatibili");
        let head = ["file", tr!("size", "dimensione"), tr!("why", "perché")];
        ctx.ask("file", Modal::choose(title, &head, rows, sel).with_body(body));
    }

    /// The --spec-type chooser offers what this build knows: its --help is read first.
    fn find_spec_types(&mut self, ctx: &mut Ctx) {
        if let Some(types) = self.spec_types.clone() {
            return self.choose_spec_type(ctx, &types);
        }
        let Some(inst) = ctx.hw.inst.clone() else { return self.choose_spec_type(ctx, &[]) };
        if self.specs.is_none() {
            let srv = installs::server(&inst);
            self.specs = Some(Task::once(move || draft::build_spec_types(&srv)));
        }
    }

    fn choose_spec_type(&mut self, ctx: &mut Ctx, types: &[String]) {
        let mut values: Vec<String> = vec![String::new()];
        if types.is_empty() {
            // the build's list couldn't be read: the ones Corral knows
            if let Some(Choices::List(known)) = FIELDS.iter().find(|f| f.key == "spec_type").map(|f| &f.choices) {
                values.extend(known.iter().filter(|v| !v.is_empty()).map(|v| v.to_string()));
            }
        } else {
            values.extend(types.iter().cloned());
        }
        let cur = self.preset["spec_type"].clone();
        let rows = values
            .iter()
            .map(|v| {
                let shown =
                    if v.is_empty() { tr!("(server default)", "(default server)").to_string() } else { v.clone() };
                vec![cell(shown), sp(spec_note(v, !self.preset["draft"].is_empty()), st(DIM))]
            })
            .collect();
        let sel = values.iter().position(|v| *v == cur).unwrap_or(0);
        self.spec_rows = values;
        let title = tr!("speculative type · this build's", "tipo speculative · quelli di questa build");
        ctx.ask("spec", Modal::choose(title, &[tr!("value", "valore"), tr!("what it does", "cosa fa")], rows, sel));
    }

    fn answer(&mut self, tag: &str, a: &Answer, ctx: &mut Ctx) {
        // the chooser's field, not the row under the cursor now: a chooser that reads the disk first
        // (draft, LoRA) opens a moment later, and the cursor may have moved meanwhile
        let f = &FIELDS[self.asking];
        let n_dev = ctx.hw.devs.len();
        let n_files = self.picks.len().max(1); // the "(none found)" row stands in for an empty list
        match (tag, a) {
            ("spec", Answer::Pick(i)) => {
                if let Some(v) = self.spec_rows.get(*i).cloned() {
                    self.set(ctx, "spec_type", v);
                }
            }
            ("list", Answer::Pick(i)) => {
                if let Choices::List(c) = f.choices {
                    self.set(ctx, f.key, c[*i].to_string());
                }
            }
            ("file", Answer::Pick(i)) if *i < self.picks.len() => self.set(ctx, f.key, ps(&self.picks[*i].clone())),
            ("file", Answer::Pick(i)) if *i < n_files => {}
            ("file", Answer::Pick(i)) if *i == n_files => self.set(ctx, f.key, String::new()),
            ("file", Answer::Pick(_)) => ctx.ask(
                "path",
                Modal::prompt(pick(f.label), tr!("path of the .gguf file", "percorso del file .gguf"), ""),
            ),
            ("path", Answer::Text(t)) if !t.is_empty() => {
                let p = expand(t);
                if p.is_file() {
                    self.set(ctx, f.key, ps(&p))
                } else {
                    ctx.error(trf!("{} doesn't exist", "{} non esiste", p.display()))
                }
            }
            ("ot", Answer::Pick(i)) if *i < OT_PRESETS.len() => self.set(ctx, "ot", OT_PRESETS[*i].0.into()),
            ("ot", Answer::Pick(i)) if *i == OT_PRESETS.len() => self.set(ctx, "ot", String::new()),
            ("ot", Answer::Pick(_)) => {
                let cur = self.preset["ot"].clone();
                let hint = tr!(r"e.g. blk\.(1[0-9])\.ffn_.*_exps=CPU", r"es. blk\.(1[0-9])\.ffn_.*_exps=CPU");
                ctx.ask("otfree", Modal::prompt(pick(f.label), hint, &cur))
            }
            ("otfree", Answer::Text(t)) => self.submit(t.clone(), ctx),
            ("rpc", Answer::Pick(i)) if *i < self.hosts.len() => {
                let host = self.hosts[*i].clone();
                self.set(ctx, "rpc", host);
            }
            ("rpc", Answer::Pick(i)) if *i == self.hosts.len() => self.set(ctx, "rpc", String::new()),
            ("rpc", Answer::Pick(_)) => {
                let cur = self.preset["rpc"].clone();
                let hint = tr!(
                    "hosts from ~/.ssh/config separated by commas, each with Corral",
                    "host di ~/.ssh/config separati da virgola, ognuno con Corral"
                );
                ctx.ask(
                    "rpc_list",
                    Modal::prompt(tr!("other hosts' GPUs (RPC)", "GPU di altri host (RPC)"), hint, &cur),
                );
            }
            ("rpc_list", Answer::Text(t)) => self.set(ctx, "rpc", t.clone()),
            ("device", Answer::Pick(i)) if *i < n_dev => {
                let name = ctx.hw.devs[*i].name.clone();
                self.set(ctx, "device", name);
            }
            ("device", Answer::Pick(i)) if *i == n_dev => self.set(ctx, "device", String::new()),
            ("device", Answer::Pick(i)) if *i == n_dev + 1 => self.set(ctx, "device", "none".into()),
            ("device", Answer::Pick(_)) => {
                let cur = self.preset["device"].clone();
                let hint = tr!(
                    "names separated by commas, e.g. Vulkan0,Vulkan1",
                    "nomi separati da virgola, es. Vulkan0,Vulkan1"
                );
                ctx.ask("devices", Modal::prompt(tr!("devices", "dispositivi"), hint, &cur));
            }
            ("devices", Answer::Text(t)) => {
                let v = if t == "auto" { String::new() } else { t.replace(' ', "") };
                self.set(ctx, "device", v);
            }
            ("defaults", Answer::Yes) => {
                // the API keys (handed out to clients), where it listens and the vision file stay
                let mut p = self.defaults.clone();
                for k in KEPT_BY_RESET {
                    p.insert(k.into(), self.preset[k].clone());
                }
                self.preset = p;
                self.store(ctx);
                ctx.toast(tr!("preset back to the defaults", "preset riportato ai default"), OK);
            }
            ("restart", Answer::Yes) => {
                if let Some(id) = self.running_this(ctx).map(|s| s.id) {
                    match ctx.restart(id) {
                        Ok(()) => self.changed = false,
                        Err(e) => ctx.error(e),
                    }
                }
            }
            ("fit", Answer::Yes) => {
                let fitted = self.fitted.clone();
                preset::apply_fit(&mut self.preset, &fitted);
                self.store(ctx);
                ctx.toast(tr!("llama-fit-params values applied", "valori di llama-fit-params applicati"), OK);
            }
            _ => {}
        }
    }

    fn submit(&mut self, v: String, ctx: &mut Ctx) {
        let Some(i) = self.field() else { return };
        let f = &FIELDS[i];
        let v = typed_value(&v, f.default);
        match preset::check(f.key, &v) {
            Ok(()) => {
                self.table.done();
                self.set(ctx, f.key, v);
            }
            Err(e) => ctx.error(e),
        }
    }

    fn estimate(&mut self, ctx: &mut Ctx) {
        let Some(inst) = ctx.hw.inst.clone() else {
            return ctx.error(tr!("no active install", "nessuna installazione attiva"));
        };
        let (model, p) = (self.model.clone(), self.preset.clone());
        self.est = Some(Task::once(move || preset::fit_params(&inst, &model, &p)));
    }

    fn show_fit(&mut self, fit: Fit, ctx: &mut Ctx) {
        let mut body: Vec<Line<'static>> = fit.breakdown.iter().map(|l| Line::from(cell(l.clone()))).collect();
        body.push(Line::default());
        body.extend(fit.verdict.iter().map(|l| Line::from(sp(l.clone(), st(LOAD)))));
        for k in ["mmproj", "draft"] {
            if let Ok(m) = fs::metadata(&self.preset[k]) {
                let msg = trf!("+ {k} {} not in the estimate", "+ {k} {} non incluso nella stima", size(m.len()));
                body.push(Line::from(sp(msg, st(WARN))));
            }
        }
        let hosts = preset::rpc_hosts(&self.preset);
        if !hosts.is_empty() {
            let msg = trf!(
                "this computer's estimate: at launch the GPUs of {} are added",
                "stima di questo computer: all'avvio si aggiungono le GPU di {}",
                hosts.join(", ")
            );
            body.push(Line::from(sp(msg, st(WARN))));
        }
        body.extend(fit.tail.iter().map(|l| Line::from(sp(l.clone(), st(ERR)))));
        let shown = if fit.fitted.is_empty() { "—".to_string() } else { fit.fitted.clone() };
        body.push(Line::from(vec![
            sp(tr!("fitted parameters: ", "parametri adattati: "), st(DIM)),
            sp(shown, bold(FG)),
        ]));
        let title = tr!("memory estimate · llama-fit-params", "stima memoria · llama-fit-params");
        if preset::apply_fit(&mut self.preset.clone(), &fit.fitted) {
            body.push(Line::default());
            body.push(Line::from(sp(
                tr!("apply these values to the preset?", "applico questi valori al preset?"),
                st(FG),
            )));
            self.fitted = fit.fitted;
            ctx.ask("fit", Modal::confirm(title, body, true));
        } else {
            ctx.ask("info", Modal::info(title, if fit.ok { LOAD } else { ERR }, body));
        }
    }
}

impl Config {
    /// b measures speculative decoding: the cursor is on its rows and the preset speculates.
    fn spec_bench(&self) -> bool {
        self.field().is_some_and(|i| FIELDS[i].sec == "draft") && bench::speculates(&self.preset)
    }
}

/// What a --spec-type value does, for its chooser (`draft`: the preset has a draft model).
fn spec_note(v: &str, draft: bool) -> String {
    let note = match v {
        "" if draft => tr!("draft-simple with the draft model", "draft-simple col modello draft"),
        "" => tr!("off, unless a draft model is set", "spento, salvo un modello draft impostato"),
        "none" => tr!("off", "spento"),
        "draft-simple" | "draft" => tr!(
            "a smaller model drafts (needs the draft model)",
            "un modello più piccolo propone (serve il modello draft)"
        ),
        "draft-mtp" | "mtp" => {
            tr!("the model's own MTP heads: no draft model", "le teste MTP del modello: nessun draft")
        }
        "draft-eagle3" | "eagle3" => tr!("an EAGLE3 head as the draft model", "una testa EAGLE3 come modello draft"),
        v if v.starts_with("ngram") => tr!(
            "n-grams from the context: no draft model, good on code and edits",
            "n-grammi dal contesto: nessun draft, buono su codice e modifiche"
        ),
        _ => "",
    };
    if draft || !(v.starts_with("draft-simple") || v.starts_with("draft-eagle3")) {
        note.to_string()
    } else {
        trf!("{note} · no draft model set", "{note} · nessun modello draft impostato")
    }
}

impl Config {
    /// Under the table: what the selected parameter does, then what the keys do right now.
    fn help_panel(&self) -> (String, Vec<Line<'static>>) {
        let Some(i) = self.field() else {
            let what = tr!(
                "loading, batch, cache, LoRA, endpoints: enter or t shows or hides them",
                "caricamento, batch, cache, LoRA, endpoint: invio o t per mostrarli o nasconderli"
            );
            return (tr!(" advanced parameters ", " parametri avanzati ").into(), vec![Line::from(sp(what, st(FG)))]);
        };
        let fl = &FIELDS[i];
        let short = help::of(fl.key).map_or("", |h| h.0);
        let def = if fl.default.is_empty() { tr!("server default", "default del server") } else { fl.default };
        let dense = self.gguf.as_ref().is_some_and(|g| g.experts == 0);
        let status = if self.table.editing.is_some() {
            OptionTable::hint(fl.default)
        } else if self.est.is_some() {
            sp(
                format!(
                    "{} {}",
                    spinner(),
                    tr!("llama-fit-params: working out the memory…", "llama-fit-params: calcolo memoria…")
                ),
                st(LOAD),
            )
        } else if self.drafts.is_some() || self.specs.is_some() || self.loras.is_some() {
            let what = if self.drafts.is_some() {
                tr!("reading the local models' tokenizers…", "leggo i tokenizer dei modelli locali…")
            } else if self.loras.is_some() {
                tr!("looking for LoRA files in the model folders…", "cerco i file LoRA nelle cartelle modelli…")
            } else {
                tr!("reading the build's speculative types…", "leggo i tipi speculative della build…")
            };
            sp(format!("{} {what}", spinner()), st(CYAN))
        } else if fl.sec == "draft" && bench::speculates(&self.preset) {
            sp(
                tr!(
                    "b: benchmark with and without speculative decoding · ? explanation",
                    "b: benchmark con e senza speculative decoding · ? spiegazione"
                ),
                st(CYAN),
            )
        } else if fl.sec == "moe" && dense {
            sp(
                tr!(
                    "this model is dense (not MoE): nothing changes here",
                    "questo modello è denso (non MoE): qui non cambia nulla"
                ),
                st(WARN),
            )
        } else {
            sp(
                trf!(
                    "default: {def} · ? explanation · bold = changed, grey = not in this build",
                    "default: {def} · ? spiegazione · grassetto = cambiato, grigio = non in questa build"
                ),
                st(DIM),
            )
        };
        let title = format!(" {} · {} ", pick(fl.label), help::flag(fl));
        (title, vec![Line::from(sp(short, st(FG))), Line::from(status)])
    }
}

impl Screen for Config {
    fn title(&self) -> String {
        trf!("set up · {} · {}", "configura · {} · {}", fname(&ps(&self.model)), self.pname)
    }

    fn keys(&self, ctx: &Ctx) -> Vec<Key> {
        if self.table.editing.is_some() {
            return vec![
                (KeyCode::Enter, tr!("enter", "invio"), tr!("confirm", "conferma")),
                (KeyCode::Esc, "esc", tr!("cancel", "annulla")),
            ];
        }
        let restart = self.changed && self.running_this(ctx).is_some();
        let mut k = vec![(KeyCode::Enter, tr!("enter", "invio"), tr!("edit", "modifica"))];
        if restart {
            k.push((KeyCode::Char('r'), "r", tr!("restart to apply", "riavvia per applicare")));
        }
        k.extend([
            (KeyCode::Char('a'), "a", tr!("start server", "avvia server")),
            (KeyCode::Char('m'), "m", tr!("memory estimate", "stima memoria")),
            (KeyCode::Char('b'), "b", if self.spec_bench() { tr!("bench draft", "bench draft") } else { "benchmark" }),
            (KeyCode::Char('o'), "o", tr!("optimize", "ottimizza")),
            (KeyCode::Char('?'), "?", tr!("help", "aiuto")),
            (
                KeyCode::Char('t'),
                "t",
                if self.adv { tr!("hide advanced", "nascondi avanzate") } else { tr!("advanced", "avanzate") },
            ),
            (KeyCode::Char('d'), "d", tr!("reset to defaults", "ripristina default")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]);
        k
    }

    fn more_keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::Char('r'), "r", tr!("restart the running server", "riavvia il server attivo")),
            (KeyCode::Char('v'), "v", tr!("control room", "sala controllo")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let install = ctx.hw.inst.as_ref().map_or("", |i| i.name.as_str());
        if self.shown.as_ref().is_none_or(|s| s.install != install) {
            self.shown = Some(self.show(ctx)); // after a change only: it asks the disk
        }
        let Some(cached) = self.shown.take() else { return };
        let cmd_h = command_height(&cached.cmd, area.width, 6);
        let (help_title, mut help_lines) = self.help_panel();
        if self.changed
            && let Some(s) = self.running_this(ctx)
        {
            let msg = trf!(
                "● {} is running with the old values: r restarts it to apply",
                "● {} è in esecuzione coi valori di prima: r lo riavvia per applicarli",
                s.dash.alias()
            );
            help_lines.push(Line::from(sp(msg, bold(WARN))));
        }
        let help_h = wrapped(&help_lines, area.width.saturating_sub(4)).clamp(2, 4) + 2;
        let [info, table, help_area, cmd] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Fill(1),
            Constraint::Length(help_h),
            Constraint::Length(cmd_h),
        ])
        .areas(area);
        let gpus: Vec<String> = ctx
            .hw
            .devs
            .iter()
            .map(|x| trf!("{} {}/{} MiB free", "{} {}/{} MiB liberi", x.name, x.free, x.total))
            .collect();
        let gpus = if gpus.is_empty() { tr!("no GPU", "nessuna GPU").into() } else { gpus.join(" · ") };
        let inst = ctx.hw.inst.as_ref().map_or(tr!("no install", "nessuna installazione").into(), |i| {
            format!("llama.cpp {} ({})", i.name, i.backend)
        });
        let shape = match &self.gguf {
            Some(g) if g.experts > 0 => {
                trf!(
                    "  {} · {} layers · MoE {} experts",
                    "  {} · {} layer · MoE {} esperti",
                    g.arch,
                    g.layers,
                    g.experts
                )
            }
            Some(g) => trf!("  {} · {} layers", "  {} · {} layer", g.arch, g.layers),
            None => String::new(),
        };
        f.render_widget(
            Paragraph::new(vec![
                Line::from(vec![
                    sp(short(&ps(&self.model)), bold(FG)),
                    sp(format!("  {}", size(self.size)), st(DIM)),
                    sp(shape, st(CYAN)),
                ]),
                Line::from(sp(format!("{inst} · {gpus}"), st(DIM))),
            ]),
            info,
        );
        let flags = Self::flags(ctx);
        let changed = |i: usize| self.defaults.get(FIELDS[i].key) != Some(&self.preset[FIELDS[i].key]);
        let hidden: Vec<usize> = (0..FIELDS.len()).filter(|&i| self.hidden(i)).collect();
        let n_hidden = hidden.len();
        let n_changed = hidden.iter().filter(|&&i| changed(i)).count();
        let rows = self
            .rows()
            .into_iter()
            .map(|r| {
                let Some(i) = r else {
                    let what = if self.adv {
                        tr!("▾ hide advanced", "▾ nascondi avanzate").into()
                    } else {
                        trf!(
                            "▸ {n_hidden} more parameters ({n_changed} changed)",
                            "▸ altri {n_hidden} parametri ({n_changed} cambiati)"
                        )
                    };
                    return vec![sp("…", st(DIM)), sp(what, st(CYAN)), sp(tr!("enter or t", "invio o t"), st(DIM))];
                };
                let fl = &FIELDS[i];
                let v = &self.preset[fl.key];
                let mut shown = match (fl.key, v.is_empty()) {
                    ("api_key", _) => keys_summary(v),
                    (_, true) => tr!("(server default)", "(default server)").into(),
                    ("mmproj" | "draft" | "lora", false) => short(v),
                    _ => v.clone(),
                };
                let ok = preset::supported(fl, flags.as_deref());
                let style = if cached.missing.contains(&fl.key) {
                    st(ERR)
                } else if ok && changed(i) {
                    bold(FG)
                } else {
                    st(DIM)
                };
                if !ok {
                    shown = trf!("{shown} · not in this build", "{shown} · non in questa build");
                }
                let label = if ok { cell(pick(fl.label)) } else { sp(pick(fl.label), st(DIM)) };
                vec![sp(preset::section_name(fl.sec), st(sec_color(fl.sec))), label, sp(shown, style)]
            })
            .collect();
        let head = [tr!("section", "sezione"), tr!("parameter", "parametro"), tr!("value", "valore")];
        self.table.draw(f, table, &head, rows, ctx);
        let help_block = block(help_title, bold(CYAN), DIM);
        f.render_widget(Paragraph::new(help_lines).wrap(Wrap { trim: true }).block(help_block), help_area);
        command_panel(f, cmd, tr!("command", "comando"), &cached.cmd);
        self.shown = Some(cached);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if let Ev::Answer(ALREADY, Answer::Pick(i)) = ev {
            return on_already(ctx, *i, &self.model, &self.preset);
        }
        if let Ev::Answer("specbench", Answer::Yes) = ev {
            return Act::Push(Box::new(super::bench::SpecBench::new(&self.model, &self.preset)));
        }
        if let Ev::Answer(tag, a) = ev {
            self.answer(tag, a, ctx);
            return Act::None;
        }
        match self.table.on(ev) {
            Some(Opt::Submit(v)) => {
                self.submit(v, ctx);
                return Act::None;
            }
            Some(Opt::Open(i)) if self.rows().get(i).copied().flatten().is_some_and(|f| FIELDS[f].key == "api_key") => {
                let scope = KeyScope::Preset { model: self.model.clone(), name: self.pname.clone() };
                return Act::Push(Box::new(ApiKeys::new(scope)));
            }
            Some(Opt::Open(i)) => {
                self.edit(i, ctx);
                return Act::None;
            }
            Some(Opt::Done) => return Act::None,
            Some(Opt::Pass) => return Act::Pass,
            None => {}
        }
        match key(ev) {
            Some(KeyCode::Char('a')) => start(ctx, &self.model, &self.preset),
            Some(KeyCode::Char('r')) if self.running_this(ctx).is_some() => {
                let q = trf!(
                    "restart {} with the preset {}? (requests in progress stop)",
                    "riavvio {} col preset {}? (le richieste in corso si interrompono)",
                    fname(&ps(&self.model)),
                    self.pname
                );
                ctx.ask("restart", Modal::ask(&q, false));
                Act::None
            }
            Some(KeyCode::Char('v')) => Act::Push(Box::new(dashboard::Servers::new())),
            Some(KeyCode::Char('m')) if self.est.is_none() => {
                self.estimate(ctx);
                Act::None
            }
            Some(KeyCode::Char('t')) => {
                self.toggle();
                Act::None
            }
            Some(KeyCode::Char('b')) if self.spec_bench() => {
                let mut body = vec![Line::from(sp(
                    tr!(
                        "llama-server starts twice, one run after the other: with this preset's speculative decoding, then without; the same prompt to both",
                        "llama-server parte due volte, una prova dopo l'altra: con lo speculative decoding di questo preset, poi senza; lo stesso prompt a entrambe"
                    ),
                    st(FG),
                ))];
                let running = running_copy(ctx, &self.model).is_some();
                if running {
                    body.push(Line::default());
                    body.push(Line::from(sp(
                        tr!(
                            "⚠ this model is already running: two copies may not fit in memory",
                            "⚠ questo modello è già in esecuzione: due copie potrebbero non stare in memoria"
                        ),
                        st(WARN),
                    )));
                }
                let title = tr!("benchmark with and without the draft", "benchmark con e senza draft");
                ctx.ask("specbench", Modal::confirm(title, body, !running));
                Act::None
            }
            Some(KeyCode::Char('b')) => Act::Push(Box::new(super::bench::Bench::new(ctx, &self.model, &self.preset))),
            Some(KeyCode::Char('o')) => Act::Push(Box::new(super::tune::Tune::new(ctx, &self.model))),
            Some(KeyCode::Char('?')) => {
                if let Some(i) = self.field() {
                    ctx.ask("info", Modal::info(pick(FIELDS[i].label), CYAN, explain(&FIELDS[i])));
                }
                Act::None
            }
            Some(KeyCode::Char('d')) => {
                let question = tr!(
                    "put every parameter back to its default? (the API keys, host and mmproj stay)",
                    "riporto tutti i parametri ai valori di default? (API key, host e mmproj restano)"
                );
                ctx.ask("defaults", Modal::ask(question, false));
                Act::None
            }
            _ => Act::Pass,
        }
    }

    /// Back from «ottimizza», which may have saved presets and selected one of them.
    fn resume(&mut self, ctx: &mut Ctx) {
        let mmproj = self.preset["mmproj"].clone(); // may come from the caller, not saved yet
        self.pname = preset::preset_name(&ctx.state, &self.model);
        self.preset = preset::get_preset(&ctx.state, &self.model);
        self.preset.insert("mmproj".into(), mmproj);
        self.shown = None;
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if !std::mem::replace(&mut self.refreshed, true) {
            ctx.refresh_devices(); // the free VRAM it shows, with the servers running now (B19)
        }
        if let Some((found, others)) = super::answer(&mut self.drafts) {
            self.choose_draft(ctx, found, others);
        }
        if let Some(loras) = super::answer(&mut self.loras) {
            let f = &FIELDS[self.asking];
            let cur = self.preset[f.key].clone();
            self.choose_file(ctx, pick(f.label), loras, &cur);
        }
        if let Some(types) = super::answer(&mut self.specs) {
            self.spec_types = Some(types.clone());
            self.choose_spec_type(ctx, &types);
        }
        if let Some(t) = self.est.as_mut()
            && let Some(r) = t.poll().pop()
        {
            self.est = None;
            match r {
                Ok(fit) => self.show_fit(fit, ctx),
                Err(e) => ctx.error(format!("llama-fit-params: {e}")),
            }
        }
        Act::None
    }
}

/// What "reset to defaults" leaves as it is: the API keys given to clients, where the server
/// listens, the vision file found for the model.
const KEPT_BY_RESET: [&str; 3] = ["api_key", "host", "mmproj"];

/// This computer's running server of `model` (a single-model one).
pub fn running_copy<'a>(ctx: &'a Ctx, model: &Path) -> Option<&'a Server> {
    let m = ps(model);
    ctx.servers.iter().find(|s| !s.dash.is_router() && s.host().is_none() && s.running() && s.dash.info.model == m)
}

/// The tag of the "it already runs" question; its answer goes to `on_already`.
pub const ALREADY: &str = "already";

/// Start `model`, or, when it already runs here, ask: its dashboard, another copy, or nothing (U4).
pub fn start(ctx: &mut Ctx, model: &Path, p: &Preset) -> Act {
    let Some(s) = running_copy(ctx, model) else { return started(ctx, model, p) };
    let title = trf!("{} already runs at {}", "{} è già in esecuzione su {}", s.dash.alias(), s.dash.info.endpoint);
    let rows = vec![
        vec![cell(tr!("open its dashboard", "apri la sua dashboard")), sp("", st(DIM))],
        vec![
            cell(tr!("start another copy", "avvia un'altra copia")),
            sp(tr!("on the next free port", "sulla prima porta libera"), st(DIM)),
        ],
        vec![cell(tr!("cancel", "annulla")), sp("", st(DIM))],
    ];
    ctx.ask(ALREADY, Modal::choose(&title, &["", ""], rows, 0));
    Act::None
}

/// The answer to `start`'s question.
pub fn on_already(ctx: &mut Ctx, pick: usize, model: &Path, p: &Preset) -> Act {
    match pick {
        0 => running_copy(ctx, model).map_or(Act::None, |s| Act::Push(dashboard::screen_of(s))),
        1 => started(ctx, model, p),
        _ => Act::None,
    }
}

fn started(ctx: &mut Ctx, model: &Path, p: &Preset) -> Act {
    match launch(ctx, model, p) {
        Ok(s) => Act::Push(s),
        Err(e) => {
            ctx.error(e);
            Act::None
        }
    }
}

/// Start llama-server for `model` under the dashboard (the port moves if it's taken). A preset
/// that uses other hosts' GPUs first links them (`Lending`).
pub fn launch(ctx: &mut Ctx, model: &Path, p: &Preset) -> Result<Box<dyn Screen>, String> {
    let inst =
        ctx.hw.inst.clone().ok_or(tr!("no active llama.cpp install", "nessuna installazione di llama.cpp attiva"))?;
    preset::mark_used(&mut ctx.state, model);
    ctx.save();
    let launch = server::model_launch(&inst, &ctx.hw.version, model, p);
    let hosts = preset::rpc_hosts(p);
    if !hosts.is_empty() {
        return Ok(Box::new(Lending::new(launch, hosts)));
    }
    for note in &launch.notes {
        ctx.toast(format!("⚠ {note}"), WARN);
    }
    Ok(Box::new(dashboard::Live::start(ctx, &launch, vec![])?))
}

/// Before a server that uses other hosts' GPUs: their RPC servers, each through ssh (see
/// `remote::rpc_links`), then the dashboard. Esc gives up (the links close again).
pub struct Lending {
    launch: Launch,
    hosts: Vec<String>,
    task: Task<Result<Vec<RpcLink>, String>>,
}

impl Lending {
    fn new(launch: Launch, hosts: Vec<String>) -> Self {
        let wanted = hosts.clone();
        let task = Task::once(move || remote::rpc_links(&wanted));
        Self { launch, hosts, task }
    }
}

impl Screen for Lending {
    fn title(&self) -> String {
        tr!("hosts' GPUs", "GPU degli host").into()
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![(KeyCode::Esc, "esc", tr!("cancel", "annulla"))]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, _ctx: &Ctx) {
        let t = vec![
            Line::from(sp(
                trf!("{} linking the GPUs of {}…", "{} collego le GPU di {}…", spinner(), self.hosts.join(", ")),
                bold(WARN),
            )),
            Line::default(),
            Line::from(sp(
                tr!(
                    "on each host Corral starts llama.cpp's RPC server, reachable only through the ssh tunnel;",
                    "su ogni host Corral avvia il server RPC di llama.cpp, raggiungibile solo dal tunnel ssh;"
                ),
                st(DIM),
            )),
            Line::from(sp(
                tr!(
                    "then llama-server starts here and loads part of the model there",
                    "poi llama-server parte qui e ci carica una parte del modello"
                ),
                st(DIM),
            )),
        ];
        f.render_widget(Paragraph::new(t).wrap(Wrap { trim: true }), area);
    }

    fn on(&mut self, _ev: &Ev, _ctx: &mut Ctx) -> Act {
        Act::Pass // Esc goes back; the links that open later close at once
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        let Some(result) = self.task.poll().pop() else {
            return if self.task.done { Act::Pop } else { Act::None };
        };
        let started = result.and_then(|links| {
            server::add_rpc(&mut self.launch, &links, &ctx.hw.version)?;
            for note in &self.launch.notes {
                ctx.toast(format!("⚠ {note}"), WARN);
            }
            dashboard::Live::start(ctx, &self.launch, links)
        });
        match started {
            Ok(live) => Act::Replace(Box::new(live)),
            Err(e) => {
                ctx.error(e);
                Act::Pop
            }
        }
    }
}

// -- API keys --------------------------------------------------------------------------------------

/// Whose API keys `ApiKeys` edits.
#[derive(Clone, Debug, PartialEq)]
pub enum KeyScope {
    /// preset `name` of `model`
    Preset { model: PathBuf, name: String },
    /// a multi-model profile's router
    Profile(String),
}

impl KeyScope {
    fn read(&self, state: &State) -> Keys {
        match self {
            Self::Preset { model, name } => preset::keys_of(state, model, name),
            Self::Profile(n) => state.routers.get(n).map(crate::router::keys).unwrap_or_default(),
        }
    }

    fn write(&self, ctx: &mut Ctx, keys: &Keys) {
        match self {
            Self::Preset { model, name } => preset::set_keys(&mut ctx.state, model, name, keys),
            Self::Profile(n) => {
                if let Some(p) = ctx.state.routers.get_mut(n) {
                    crate::router::set_keys(p, keys);
                }
            }
        }
        ctx.save();
    }

    /// The running server these keys are for: it got them when it started.
    fn running(&self, ctx: &Ctx) -> Option<u64> {
        match self {
            Self::Preset { model, name } => {
                running_copy(ctx, model).filter(|s| s.preset().is_empty() || s.preset() == name).map(|s| s.id)
            }
            Self::Profile(n) => super::router::running(ctx, n).map(|s| s.id),
        }
    }

    fn what(&self) -> String {
        match self {
            Self::Preset { model, name } => trf!("preset {name} of {}", "preset {name} di {}", fname(&ps(model))),
            Self::Profile(n) => trf!("profile {n}", "profilo {n}"),
        }
    }
}

/// How the API key row of an editor reads: "••••••", "•••••• + 2 clients", "3 clients", "—".
pub fn keys_summary(v: &str) -> String {
    let k = Keys::parse(v);
    let n = k.clients.len();
    let clients = if n == 1 { tr!("1 client", "1 client").to_string() } else { trf!("{n} clients", "{n} client") };
    match (k.general.is_empty(), n) {
        (true, 0) => "—".into(),
        (false, 0) => "••••••".into(),
        (true, _) => clients,
        (false, _) => format!("•••••• + {clients}"),
    }
}

/// The API keys of a preset or of a profile: the general one, and one per client (an app, a
/// device) that can be revoked without touching the others. llama-server doesn't log which key a
/// request used: the names are for the user and for the exports, which give each client its key.
pub struct ApiKeys {
    scope: KeyScope,
    list: List,
    target: String, // the client the open question is about
}

/// Keys shown with their start only: enough to tell them apart.
fn key_hint(k: &str) -> String {
    format!("{}••••••", k.chars().take(4).collect::<String>())
}

/// Copy a key (the system clipboard tool, else the terminal: as `dashboard::copy`); the toast that
/// says so shows only its start, whatever its length.
fn copy_key(ctx: &mut Ctx, key: &str) {
    let shown = key_hint(key);
    // over ssh a clipboard tool would fill this machine's clipboard: the terminal reaches the user's
    if !over_ssh() && server::clipboard(key) {
        ctx.toast(trf!("✓ copied: {shown}", "✓ copiato: {shown}"), OK);
    } else {
        use std::io::Write;
        let mut out = std::io::stdout();
        let _ = write!(out, "\x1b]52;c;{}\x07", server::base64(key.as_bytes()));
        let _ = out.flush();
        ctx.toast(trf!("copied through the terminal (OSC 52): {shown}", "copiato via terminale (OSC 52): {shown}"), OK);
    }
}

impl ApiKeys {
    pub fn new(scope: KeyScope) -> Self {
        Self { scope, list: List::new(0), target: String::new() }
    }

    /// The row under the cursor: None = the general key, Some(i) = client i (= len: "+ new").
    fn row(&self) -> Option<usize> {
        self.list.sel.checked_sub(1)
    }

    /// Store `keys`; a server running with the old ones gets them at its next start: offer it.
    fn put(&mut self, ctx: &mut Ctx, keys: &Keys) {
        self.scope.write(ctx, keys);
        if self.scope.running(ctx).is_some() {
            let q = tr!(
                "the keys change when it starts again: restart it now? (requests in progress stop)",
                "le chiavi cambiano quando riparte: lo riavvio ora? (le richieste in corso si interrompono)"
            );
            ctx.ask("restart", Modal::ask(q, false));
        }
    }

    fn ask_new(&self, ctx: &mut Ctx) {
        let hint = tr!(
            "who uses it, e.g. open-webui, continue, aider, opencode, phone: the export for that client puts its key",
            "chi la usa, es. open-webui, continue, aider, opencode, telefono: l'esportazione per quel client mette la sua chiave"
        );
        ctx.ask("new", Modal::prompt(tr!("new client key", "nuova chiave per un client"), hint, ""));
    }

    fn answer(&mut self, tag: &str, a: &Answer, ctx: &mut Ctx) {
        let mut keys = self.scope.read(&ctx.state);
        let t = std::mem::take(&mut self.target);
        match (tag, a) {
            ("new", Answer::Text(n)) if !n.trim().is_empty() => match keys.add(n) {
                Ok(key) => {
                    self.list.sel = keys.clients.len();
                    self.put(ctx, &keys);
                    copy_key(ctx, &key);
                }
                Err(e) => ctx.error(e),
            },
            ("rename", Answer::Text(n)) if !n.trim().is_empty() && *n != t => match keys.rename(&t, n) {
                Ok(()) => self.put(ctx, &keys),
                Err(e) => ctx.error(e),
            },
            ("revoke", Answer::Yes) => {
                keys.revoke(&t);
                self.put(ctx, &keys);
                ctx.toast(trf!("key of {t} revoked", "chiave di {t} revocata"), OK);
            }
            ("general", Answer::Text(v)) => {
                let typed = Keys::parse(v);
                if !typed.clients.is_empty() {
                    return ctx.error(tr!(
                        "that looks like a client's key: add clients with n",
                        "sembra la chiave di un client: i client si aggiungono con n"
                    ));
                }
                keys.general = typed.general;
                self.put(ctx, &keys);
            }
            ("restart", Answer::Yes) => {
                if let Some(id) = self.scope.running(ctx)
                    && let Err(e) = ctx.restart(id)
                {
                    ctx.error(e);
                }
            }
            _ => {}
        }
    }

    fn copy_row(&self, ctx: &mut Ctx) {
        let keys = self.scope.read(&ctx.state);
        let key = match self.row() {
            None => keys.general.first().cloned(),
            Some(i) => keys.clients.get(i).map(|c| c.1.clone()),
        };
        match key {
            Some(k) => copy_key(ctx, &k),
            None => ctx.error(tr!("no key here", "nessuna chiave qui")),
        }
    }
}

impl Screen for ApiKeys {
    fn title(&self) -> String {
        trf!("API keys · {}", "API key · {}", self.scope.what())
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::Enter, tr!("enter", "invio"), tr!("edit / new", "modifica / nuova")),
            (KeyCode::Char('n'), "n", tr!("new client key", "nuova chiave client")),
            (KeyCode::Char('c'), "c", tr!("copy", "copia")),
            (KeyCode::Char('r'), "r", tr!("rename", "rinomina")),
            (KeyCode::Char('x'), "x", tr!("revoke", "revoca")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let keys = self.scope.read(&ctx.state);
        let [intro, table, note] =
            Layout::vertical([Constraint::Length(3), Constraint::Fill(1), Constraint::Length(2)]).areas(area);
        let text = tr!(
            "Each client (an app, a device) can have a key of its own: revoking it leaves the others working. The \
             exports of a profile give a client its own key when one has its name (open-webui, continue, aider, \
             opencode, qwen-code, cline, python, shell), else the general key. llama-server doesn't log which key a \
             request used.",
            "Ogni client (un'app, un dispositivo) può avere una chiave sua: revocarla lascia funzionare gli altri. Le \
             esportazioni di un profilo danno a un client la sua chiave se ce n'è una col suo nome (open-webui, \
             continue, aider, opencode, qwen-code, cline, python, shell), altrimenti la chiave generale. llama-server \
             non scrive nel log quale chiave ha usato una richiesta."
        );
        f.render_widget(Paragraph::new(sp(text, st(DIM))).wrap(Wrap { trim: true }), intro);
        let general = match keys.general.len() {
            0 => sp(tr!("— none", "— nessuna"), st(DIM)),
            1 => sp("••••••", bold(FG)),
            n => sp(trf!("•••••• ({n} keys)", "•••••• ({n} chiavi)"), bold(FG)),
        };
        let mut rows = vec![vec![
            sp(tr!("general", "generale"), bold(SLOT)),
            general,
            sp(
                tr!("Corral and every client without its own key", "Corral e i client senza una chiave propria"),
                st(DIM),
            ),
        ]];
        for (name, key) in &keys.clients {
            rows.push(vec![
                sp(name.clone(), bold(FG)),
                sp(key_hint(key), st(FG)),
                sp(tr!("client", "client"), st(DIM)),
            ]);
        }
        rows.push(vec![sp(tr!("+ new client key…", "+ nuova chiave client…"), st(CYAN))]);
        self.list.set_len(rows.len());
        let head = [tr!("who", "chi"), tr!("key", "chiave"), ""];
        self.list.draw(f, table, &head, rows, ctx);
        let mut lines = vec![];
        if self.scope.running(ctx).is_some() {
            lines.push(Line::from(sp(
                tr!(
                    "● running: a change applies when it starts again (Corral offers the restart)",
                    "● in esecuzione: una modifica vale da quando riparte (Corral propone il riavvio)"
                ),
                st(WARN),
            )));
        }
        lines.push(Line::from(sp(
            tr!(
                "at start the keys go to llama-server in a private file, never on the command line",
                "all'avvio le chiavi arrivano a llama-server in un file privato, mai sulla riga di comando"
            ),
            st(DIM),
        )));
        f.render_widget(Paragraph::new(lines), note);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if let Ev::Answer(tag, a) = ev {
            self.answer(tag, a, ctx);
            return Act::None;
        }
        let keys = self.scope.read(&ctx.state);
        let n = keys.clients.len();
        if let Some(Hit::Open(i)) = self.list.on(ev) {
            match i.checked_sub(1) {
                None => {
                    let hint = tr!(
                        "empty = none; several separated by commas",
                        "vuoto = nessuna; più chiavi separate da virgola"
                    );
                    let cur = keys.general.join(",");
                    ctx.ask("general", Modal::prompt(tr!("general key", "chiave generale"), hint, &cur));
                }
                Some(i) if i < n => self.copy_row(ctx),
                Some(_) => self.ask_new(ctx),
            }
            return Act::None;
        }
        let client = self.row().and_then(|i| keys.clients.get(i)).map(|c| c.0.clone());
        match (key(ev), client) {
            (Some(KeyCode::Char('n')), _) => self.ask_new(ctx),
            (Some(KeyCode::Char('c')), _) => self.copy_row(ctx),
            (Some(KeyCode::Char('r')), Some(name)) => {
                ctx.ask("rename", Modal::prompt(tr!("rename the client", "rinomina il client"), "", &name));
                self.target = name;
            }
            (Some(KeyCode::Char('x')), Some(name)) => {
                let q = trf!(
                    "revoke the key of {name}? It stops working at the next start",
                    "revoco la chiave di {name}? Smette di funzionare dal prossimo avvio"
                );
                ctx.ask("revoke", Modal::ask(&q, false));
                self.target = name;
            }
            _ => return Act::Pass,
        }
        Act::None
    }
}

/// `corral -y`: the last model with its preset.
pub fn launch_last(ctx: &mut Ctx) -> Result<Box<dyn Screen>, String> {
    let last = ctx.state.last_model.clone().map(PathBuf::from).filter(|p| p.exists());
    let last =
        last.ok_or(tr!("nothing to start: no last used model", "niente da avviare: nessun ultimo modello usato"))?;
    if let Some(s) = running_copy(ctx, &last) {
        return Ok(dashboard::screen_of(s)); // the one a previous Corral left running
    }
    let p = preset::get_preset(&ctx.state, &last);
    launch(ctx, &last, &p)
}

/// The `?` window: the one line, the explanation, then flag, default and the values it takes.
pub(crate) fn explain(f: &preset::Field) -> Vec<Line<'static>> {
    let (short, long) = help::of(f.key).unwrap_or(("", ""));
    let mut lines: Vec<Line<'static>> =
        help::wrap(short, 72).into_iter().map(|l| Line::from(sp(l, bold(FG)))).collect();
    lines.push(Line::default());
    lines.extend(help::wrap(long, 72).into_iter().map(|l| Line::from(sp(l, st(FG)))));
    lines.push(Line::default());
    let row = |k: &str, v: String| Line::from(vec![sp(format!("{k:<9}"), st(DIM)), sp(v, st(LOAD))]);
    lines.push(row("flag", help::flag(f)));
    let default =
        if f.default.is_empty() { tr!("the server's", "quello del server").to_string() } else { f.default.to_string() };
    lines.push(row("default", default));
    if let Choices::List(values) = f.choices {
        let shown: Vec<&str> = values.iter().map(|v| if v.is_empty() { "(server)" } else { v }).collect();
        lines.push(row(tr!("values", "valori"), shown.join(" · ")));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::models::kit::Kit;
    use crate::tui::tests::{Harness, ctx};

    /// A GGUF with a tokenizer (gpt2 / qwen2, 3 tokens), then `padding` bytes.
    fn gguf_with_vocab(padding: usize) -> Vec<u8> {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(5u64.to_le_bytes());
        let string = |b: &mut Vec<u8>, s: &str| {
            b.extend((s.len() as u64).to_le_bytes());
            b.extend(s.as_bytes());
        };
        for (k, v) in
            [("general.architecture", "qwen3"), ("tokenizer.ggml.model", "gpt2"), ("tokenizer.ggml.pre", "qwen2")]
        {
            string(&mut b, k);
            b.extend(8u32.to_le_bytes());
            string(&mut b, v);
        }
        string(&mut b, "qwen3.block_count");
        b.extend(4u32.to_le_bytes());
        b.extend(28u32.to_le_bytes());
        string(&mut b, "tokenizer.ggml.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(3u64.to_le_bytes());
        for t in ["a", "b", "c"] {
            string(&mut b, t);
        }
        b.extend(vec![0u8; padding]);
        b
    }

    #[test]
    fn draft_chooser_offers_the_compatible_models_and_spec_types() {
        let dir = crate::hub::models_dir().join("test__drafts");
        std::fs::create_dir_all(&dir).unwrap();
        let (big, small) = (dir.join("Drafted-8B-Q4_K_M.gguf"), dir.join("Drafter-0.6B-Q4_K_M.gguf"));
        std::fs::write(&big, gguf_with_vocab(200_000)).unwrap();
        std::fs::write(&small, gguf_with_vocab(10_000)).unwrap();
        let c = ctx();
        let mut h = Harness::new(Box::new(Config::new(&c, &big, None)), c);
        h.select("modello draft").key(KeyCode::Enter);
        h.tick_until(|h| h.modal_open());
        let screen = h.draw();
        assert!(screen.contains("Drafter-0.6B") && screen.contains("stessa famiglia"), "{screen}");
        assert!(!screen.contains("1  Drafted-8B"), "not itself: {screen}");
        h.key(KeyCode::Enter); // the best one is preselected
        let screen = h.draw();
        assert!(screen.contains("Drafter-0.6B") && screen.contains("bench draft"), "{screen}");
        assert!(screen.contains("b: benchmark con e senza speculative decoding"), "{screen}");
        // the speculative types: this build's --help can't be read, so the ones Corral knows
        h.select("tipo speculative").key(KeyCode::Enter);
        h.tick_until(|h| h.modal_open());
        let screen = h.draw();
        assert!(screen.contains("ngram-mod") && screen.contains("n-grammi dal contesto"), "{screen}");
        h.key(KeyCode::Char('4')); // (server default), draft-simple, draft-mtp, ngram-mod
        assert!(h.draw().contains("ngram-mod"), "{}", h.draw());
        // b: with and without, after a question
        h.key(KeyCode::Char('b'));
        assert!(h.draw().contains("benchmark con e senza draft"), "{}", h.draw());
        h.key(KeyCode::Char('s'));
        assert_eq!(h.title(), "benchmark speculative");
        h.tick();
        assert!(h.draw().contains("✖"), "the fake install has no llama-server: {}", h.draw());
    }

    #[test]
    fn a_preset_has_a_general_key_and_one_per_client() {
        // outside the model folders: other tests' model lists stay as they expect
        let m = std::env::temp_dir().join(format!("corral-keys-{}", std::process::id())).join("Keyed-Q4_K_M.gguf");
        std::fs::create_dir_all(m.parent().unwrap()).unwrap();
        std::fs::write(&m, b"GGUF keyed").unwrap();
        let c = ctx();
        let mut h = crate::tui::models::kit::Kit::new(Box::new(Config::new(&c, &m, None)), c);
        h.select("API key (generale").key(KeyCode::Enter);
        assert_eq!(h.title(), "API key · preset default di Keyed-Q4_K_M.gguf", "{}", h.draw());
        let keys = |h: &crate::tui::models::kit::Kit| preset::keys_of(&h.app.ctx.state, &m, "default");
        // the general key: typed
        h.key(KeyCode::Home).key(KeyCode::Enter).typed("principale").key(KeyCode::Enter);
        assert_eq!(keys(&h).general, ["principale"]);
        // a client's: generated (and copied)
        h.key(KeyCode::Char('n')).typed("aider").key(KeyCode::Enter);
        let k = keys(&h);
        assert_eq!((k.clients.len(), k.clients[0].0.as_str(), k.clients[0].1.len()), (1, "aider", 40));
        let screen = h.draw();
        assert!(screen.contains("aider") && !screen.contains(&k.clients[0].1), "only its start shows: {screen}");
        h.key(KeyCode::Char('n')).typed("Aider").key(KeyCode::Enter);
        assert!(h.toasts().iter().any(|t| t.contains("ha già una chiave")), "{:?}", h.toasts());
        // renamed, then revoked after a question
        h.select("aider").key(KeyCode::Char('r')).ctrl('u').typed("telefono").key(KeyCode::Enter);
        assert_eq!(keys(&h).clients[0].0, "telefono");
        h.key(KeyCode::Char('x'));
        assert!(h.draw().contains("revoco la chiave di telefono?"), "{}", h.draw());
        h.key(KeyCode::Char('s'));
        assert!(keys(&h).clients.is_empty());
        // back in the editor: the row says what there is, the command shows no key
        h.key(KeyCode::Char('n')).typed("phone").key(KeyCode::Enter);
        h.key(KeyCode::Esc);
        let screen = h.draw();
        assert!(screen.contains("•••••• + 1 client") && !screen.contains("principale"), "{screen}");
        let _ = std::fs::remove_dir_all(m.parent().unwrap());
    }

    #[test]
    fn spec_type_notes() {
        assert!(spec_note("ngram-mod", false).contains("n-grammi"));
        assert!(spec_note("draft-simple", false).contains("nessun modello draft impostato"));
        assert!(!spec_note("draft-simple", true).contains("nessun modello draft impostato"));
        assert!(spec_note("", true).contains("col modello draft"));
        assert_eq!(spec_note("future-kind", false), "");
    }

    /// A model of the test's own, outside the model folders (other tests' lists stay as they expect).
    fn own_model(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("corral-r4-{tag}-{}", std::process::id()));
        let m = dir.join("R4-Q4_K_M.gguf");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&m, b"GGUF r4").unwrap();
        m
    }

    /// R4-1: the draft chooser opens once the tokenizers are read; its answer goes to the draft
    /// even when the cursor moved meanwhile.
    #[test]
    fn the_draft_chooser_sets_the_draft_wherever_the_cursor_went() {
        let m = own_model("draft");
        let c = ctx();
        let mut k = Kit::new(Box::new(Config::new(&c, &m, None)), c);
        k.select("modello draft").key(KeyCode::Enter);
        k.key(KeyCode::Home); // the user moves while the tokenizers are read
        k.tick_until(|k| k.modal_open());
        k.key(KeyCode::Char('3')); // "path…"
        k.ctrl('u').typed(&ps(&m)).key(KeyCode::Enter);
        let p = preset::get_preset(&k.app.ctx.state, &m);
        assert_eq!((p["alias"].as_str(), p["draft"].as_str()), ("R4", ps(&m).as_str()));
        let _ = std::fs::remove_dir_all(m.parent().unwrap());
    }

    /// R4-12: the LoRA files are looked for in the background; the pick goes to the LoRA row.
    #[test]
    fn the_lora_chooser_reads_the_folders_in_the_background() {
        let m = own_model("lora");
        let c = ctx();
        let mut k = Kit::new(Box::new(Config::new(&c, &m, None)), c);
        k.key(KeyCode::Char('t')).select("adattatore LoRA").key(KeyCode::Enter);
        assert!(!k.modal_open(), "no folder walk in on(): the chooser comes from tick");
        k.key(KeyCode::Home);
        k.tick_until(|k| k.modal_open());
        assert!(k.draw().contains("adattatore LoRA"), "{}", k.draw());
        let n = k.draw().lines().filter(|l| l.contains("percorso…")).count();
        assert_eq!(n, 1);
        k.key(KeyCode::End).key(KeyCode::Enter); // "path…"
        k.ctrl('u').typed(&ps(&m)).key(KeyCode::Enter);
        let p = preset::get_preset(&k.app.ctx.state, &m);
        assert_eq!((p["alias"].as_str(), p["lora"].as_str()), ("R4", ps(&m).as_str()));
        let _ = std::fs::remove_dir_all(m.parent().unwrap());
    }

    /// The editor of preset `edit` of a model running here with preset A (of A and B).
    fn editing_while_a_runs(tag: &str, edit: &str) -> (Kit, PathBuf) {
        let m = own_model(tag);
        let mut c = ctx();
        preset::add_preset(&mut c.state, &m, "A", Preset::new()).unwrap();
        preset::add_preset(&mut c.state, &m, "B", Preset::new()).unwrap();
        preset::select_preset(&mut c.state, &m, edit);
        let mut info = crate::dashboard::Info { alias: format!("r4-{tag}"), model: ps(&m), ..Default::default() };
        info.settings.push(("preset".into(), "A".into()));
        c.servers.push(crate::tui::models::kit::sleeper(info));
        let mut k = Kit::new(Box::new(Config::new(&c, &m, None)), c);
        k.select("contesto").key(KeyCode::Enter).ctrl('u').typed("4096").key(KeyCode::Enter);
        (k, m)
    }

    /// R4-2: editing preset B while the model runs with preset A: that server isn't B's, so no "r
    /// restarts it to apply" (a restart would run A again).
    #[test]
    fn no_restart_to_apply_for_the_server_of_another_preset() {
        let _servers = crate::fake::shared_servers();
        let (mut k, m) = editing_while_a_runs("restart-b", "B");
        let s = k.draw();
        assert!(!s.contains("lo riavvia per applicarli"), "B's edits don't touch the server of A: {s}");
        k.key(KeyCode::Char('r'));
        assert!(!k.modal_open(), "{}", k.draw());
        let _ = std::fs::remove_dir_all(m.parent().unwrap());
    }

    /// R4-2: editing the preset the server runs, r restarts it with that preset, and says which.
    #[test]
    fn restart_to_apply_runs_the_preset_edited() {
        let _servers = crate::fake::shared_servers();
        let (mut k, m) = editing_while_a_runs("restart-a", "A");
        assert!(k.draw().contains("lo riavvia per applicarli"), "{}", k.draw());
        k.key(KeyCode::Char('r'));
        assert!(k.draw().contains("col preset A?"), "{}", k.draw());
        k.key(KeyCode::Char('s'));
        let ran: Vec<String> = k
            .app
            .ctx
            .relaunch
            .iter()
            .map(|(_, r)| match r {
                crate::tui::Relaunch::Model(_, p) => p.clone(),
                crate::tui::Relaunch::Profile(n) => n.clone(),
            })
            .collect();
        assert_eq!(ran, ["A"]);
        let _ = std::fs::remove_dir_all(m.parent().unwrap());
    }

    /// R4-3: a long general key (`openssl rand -hex 32`) copied: the toast shows its start only.
    #[test]
    fn copying_a_long_key_shows_only_its_start() {
        let m = own_model("longkey");
        let mut c = ctx();
        let key = "0123456789abcdef".repeat(4);
        let mut p = preset::get_preset(&c.state, &m);
        p.insert("api_key".into(), key.clone());
        preset::put_preset(&mut c.state, &m, &p).unwrap();
        let scope = KeyScope::Preset { model: m.clone(), name: "default".into() };
        let mut k = Kit::new(Box::new(ApiKeys::new(scope)), c);
        k.key(KeyCode::Home).key(KeyCode::Char('c'));
        let t = k.toasts();
        assert!(t.iter().any(|t| t.contains("0123••••••")), "{t:?}");
        assert!(!t.iter().any(|t| t.contains(&key[..8])), "{t:?}");
        let _ = std::fs::remove_dir_all(m.parent().unwrap());
    }

    /// R4-5: "reset to defaults" keeps the API keys, the host and the mmproj, and says so.
    #[test]
    fn reset_to_defaults_keeps_keys_host_and_mmproj() {
        let m = own_model("reset");
        let mut c = ctx();
        let mut keys = Keys::default();
        keys.add("phone").unwrap();
        preset::set_keys(&mut c.state, &m, "default", &keys);
        let mut p = preset::get_preset(&c.state, &m);
        for (k, v) in [("host", "0.0.0.0"), ("mmproj", "/x/mmproj.gguf"), ("ctx", "4096")] {
            p.insert(k.into(), v.into());
        }
        preset::put_preset(&mut c.state, &m, &p).unwrap();
        let mut k = Kit::new(Box::new(Config::new(&c, &m, None)), c);
        k.key(KeyCode::Char('d'));
        assert!(k.draw().contains("API key, host e mmproj restano"), "{}", k.draw());
        k.key(KeyCode::Char('s'));
        let p = preset::get_preset(&k.app.ctx.state, &m);
        assert_eq!(preset::keys_of(&k.app.ctx.state, &m, "default"), keys);
        assert_eq!((p["host"].as_str(), p["mmproj"].as_str(), p["ctx"].as_str()), ("0.0.0.0", "/x/mmproj.gguf", "0"));
        let _ = std::fs::remove_dir_all(m.parent().unwrap());
    }
}
