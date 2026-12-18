//! The «optimize» screen: the three tiers of `crate::tune` sized, measured and saved, side by side.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{BorderType, Paragraph, Wrap};

use super::widgets::{Modal, bar, block, click, command_height, command_panel, key, masked, spinner, wrapped};
use super::{Act, Answer, Ctx, Ev, Key, Screen, Task, config};
use crate::common::*;
use crate::installs::{self, Install};
use crate::preset::{self, Gguf};
use crate::tune::*;
use crate::{bench, hub};

// -- the screen ------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Waiting,
    Fitting,
    Measuring,
    Done,
}

struct Row {
    tier: Tier,
    plan: Plan,
    preset: Preset, // the first attempt until llama-fit-params has sized it
    step: Step,
    fits: bool,                // llama-fit-params sized it
    vram: Option<(u64, u64)>,  // MiB it takes, MiB free
    speed: Option<(f64, f64)>, // pp512, tg128 tokens/s
    error: String,
}

enum Msg {
    Step(usize, Step),
    Fitted(usize, Result<(Preset, Option<(u64, u64)>), String>),
    Measured(usize, Result<(f64, f64), String>),
    Line(String), // llama-bench's progress
}

pub struct Tune {
    model: PathBuf,
    inst: Option<Install>,
    gguf: Option<Gguf>,
    size: u64,
    rows: Vec<Row>,
    sel: usize,
    task: Option<Task<Msg>>,
    cancel: Arc<AtomicBool>,
    last: String,
    cards: Vec<Rect>,
    launch_after_save: bool,
    warned: bool, // the first tick: fresh VRAM figures, a word on the other servers
    /// the command shown, and what it was made from (install, preset): made again only when they
    /// change, since making it may write the preset's key file (no disk in draw)
    shown: Option<(String, Preset, String)>,
}

impl Tune {
    pub fn new(ctx: &Ctx, model: &Path) -> Self {
        let mut t = Self {
            model: model.into(),
            inst: ctx.hw.inst.clone(),
            gguf: preset::gguf_info(model),
            size: preset::model_size(model),
            rows: vec![],
            sel: 1, // normal
            task: None,
            cancel: Arc::new(AtomicBool::new(false)),
            last: String::new(),
            cards: vec![],
            launch_after_save: false,
            warned: false,
            shown: None,
        };
        t.plan(ctx);
        t.run();
        t
    }

    /// The tiers' starting values, from the model's current preset and this computer's GPUs.
    fn plan(&mut self, ctx: &Ctx) {
        let base = preset::get_preset(&ctx.state, &self.model);
        let train = self.gguf.as_ref().map_or(0, |g| g.ctx);
        let vram = ctx.hw.devs.iter().map(|d| d.total).max().unwrap_or(0);
        self.rows = TIERS
            .iter()
            .map(|&tier| {
                let plan = plan(tier, &base, train, vram);
                let preset = plan.attempts[0].clone();
                Row {
                    tier,
                    plan,
                    preset,
                    step: Step::Waiting,
                    fits: false,
                    vram: None,
                    speed: None,
                    error: String::new(),
                }
            })
            .collect();
    }

    /// One thread for all three tiers, one after the other: they would compete for the GPU.
    fn run(&mut self) {
        let Some(inst) = self.inst.clone() else {
            for r in &mut self.rows {
                r.error = tr!("no active llama.cpp install", "nessuna installazione di llama.cpp attiva").into();
                r.step = Step::Done;
            }
            return;
        };
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        let model = self.model.clone();
        let plans: Vec<(&'static str, Plan)> = self.rows.iter().map(|r| (r.tier.name(), r.plan.clone())).collect();
        let layers = self.gguf.as_ref().map_or(0, |g| g.layers);
        self.task = Some(Task::spawn(move |tx| {
            for (i, (name, plan)) in plans.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let _ = tx.send(Msg::Step(i, Step::Fitting));
                let fitted = fit_tier(&inst, &model, plan, layers);
                let ready = fitted.as_ref().ok().map(|(p, _)| p.clone());
                let _ = tx.send(Msg::Fitted(i, fitted));
                let Some(p) = ready else { continue };
                let _ = tx.send(Msg::Step(i, Step::Measuring));
                let mut progress = |l: String| {
                    let _ = tx.send(Msg::Line(l));
                };
                let rec = bench::measure_preset(&inst, &model, name, &p, &cancel, &mut progress);
                let _ = tx.send(Msg::Measured(i, rec.map(|r| (r.pp, r.tg))));
            }
        }));
    }

    fn running(&self) -> bool {
        self.task.is_some()
    }

    /// Enter / a: save the tiers that fit, asking first when that replaces presets with their
    /// names. true = saved right away (no question needed).
    fn ask_save(&mut self, launch: bool, ctx: &mut Ctx) -> bool {
        if self.running() {
            ctx.toast(
                tr!("wait for the tests to end (esc cancels them)", "aspetta la fine dei test (esc li annulla)"),
                WARN,
            );
            return false;
        }
        if !self.rows[self.sel].fits {
            let tier = self.rows[self.sel].tier.name();
            ctx.error(trf!("the {tier} profile wasn't verified", "il profilo {tier} non è stato verificato"));
            return false;
        }
        self.launch_after_save = launch;
        let saved = preset::preset_names(&ctx.state, &self.model);
        let replaced: Vec<&str> = TIERS.iter().map(|t| t.name()).filter(|n| saved.iter().any(|s| s == n)).collect();
        if replaced.is_empty() {
            self.store(ctx);
            return true;
        }
        let q = trf!(
            "replace the presets already saved as {}?",
            "sostituisco i preset già salvati {}?",
            replaced.join(", ")
        );
        ctx.ask("replace", Modal::ask(&q, true));
        false
    }

    fn store(&mut self, ctx: &mut Ctx) {
        let ready: Vec<(Tier, &Preset)> = self.rows.iter().filter(|r| r.fits).map(|r| (r.tier, &r.preset)).collect();
        let names: Vec<&str> = ready.iter().map(|(t, _)| t.name()).collect();
        let chosen = self.rows[self.sel].tier;
        match save(&mut ctx.state, &self.model, &ready, chosen) {
            Ok(()) => {
                let names = names.join(", ");
                let chosen = chosen.name();
                ctx.toast(
                    trf!("✓ presets {names} saved · in use: {chosen}", "✓ preset {names} salvati · in uso: {chosen}"),
                    OK,
                )
            }
            Err(e) => ctx.error(e),
        }
    }

    /// The selected tier's command, its keys masked; made again only when the install or the
    /// preset changes.
    fn command(&mut self, ctx: &Ctx) -> String {
        let Some(i) = &ctx.hw.inst else { return "—".into() };
        let p = &self.rows[self.sel].preset;
        if let Some((name, made_from, cmd)) = &self.shown
            && *name == i.name
            && made_from == p
        {
            return cmd.clone();
        }
        let cmd = shell_join(&preset::build_cmd(&installs::server(i), &self.model, p, None));
        let keys = preset::Keys::parse(p.get("api_key").map_or("", String::as_str));
        let cmd = masked(&cmd, &keys.all());
        self.shown = Some((i.name.clone(), p.clone(), cmd.clone()));
        cmd
    }

    fn header(&self, ctx: &Ctx) -> Vec<Line<'static>> {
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
        let train = match self.gguf.as_ref().map_or(0, |g| g.ctx) {
            0 => String::new(),
            n => trf!(" · training context {}", " · contesto di addestramento {}", hub::thousands(n.into())),
        };
        let gpus: Vec<String> = ctx
            .hw
            .devs
            .iter()
            .map(|d| trf!("{} {} / {} MiB free", "{} {} / {} MiB liberi", d.desc, d.free, d.total))
            .collect();
        let gpus = if gpus.is_empty() { tr!("no GPU", "nessuna GPU").into() } else { gpus.join(" · ") };
        vec![
            Line::from(vec![
                sp(fname(&ps(&self.model)).to_string(), bold(FG)),
                sp(format!("  {}", size(self.size)), st(DIM)),
                sp(shape, st(CYAN)),
                sp(train, st(DIM)),
            ]),
            Line::from(sp(
                trf!("{gpus} · {} of RAM available", "{gpus} · RAM {} disponibili", size(ctx.hw.ram)),
                st(DIM),
            )),
            Line::from(sp(
                tr!(
                    "llama-fit-params fits context and layers to the memory, llama-bench measures the speed: \
                     pp512 = reading the prompt, tg128 = generation (tokens/s)",
                    "llama-fit-params adatta contesto e layer alla memoria, llama-bench misura la velocità: \
                     pp512 = lettura del prompt, tg128 = generazione (token/s)"
                ),
                st(DIM),
            )),
        ]
    }

    fn card_lines(&self, r: &Row, width: u16) -> Vec<Line<'static>> {
        let v = |k: &str| r.preset.get(k).cloned().unwrap_or_default();
        let label = |k: &str| sp(format!("{k:<7}"), st(DIM));
        let train = self.gguf.as_ref().map_or(0, |g| g.ctx);
        let longest = match (r.plan.max_ctx, train) {
            (Some(max), _) => max,
            (None, t) => t,
        };
        let ctx_shown = match v("ctx").as_str() {
            "0" | "" if longest > 0 => trf!("up to {}", "fino a {}", hub::thousands(longest.into())),
            "0" | "" => tr!("the model's", "dal modello").into(),
            n => n.parse::<u64>().map_or(n.to_string(), hub::thousands),
        };
        let all = tr!("all layers", "tutti i layer");
        let layers = match (v("ngl").as_str(), &self.gguf) {
            ("auto", _) if r.fits => all.to_string(),
            ("auto", _) => tr!("to estimate", "da stimare").to_string(),
            ("all", _) => all.to_string(),
            // + the output layer, as llama.cpp counts
            (n, Some(g)) => trf!("{n} of {} layers", "{n} di {} layer", g.layers + 1),
            (n, None) => trf!("{n} layers", "{n} layer"),
        };
        let kv = if v("ctk") == v("ctv") { v("ctk") } else { format!("{} / {}", v("ctk"), v("ctv")) };
        let mut lines = vec![
            Line::from(sp(r.tier.desc(), st(DIM))),
            Line::default(),
            Line::from(vec![label("ctx"), sp(ctx_shown, bold(FG))]),
            Line::from(vec![label("GPU"), sp(layers, st(FG))]),
            Line::from(vec![label("KV"), sp(kv, st(FG)), sp(format!("  fa {}", v("fa")), st(DIM))]),
        ];
        match r.vram {
            Some((used, free)) => {
                let frac = used as f64 / free.max(1) as f64;
                let color = if frac > 1.0 { ERR } else { r.tier.color() };
                let w = (width as usize).saturating_sub(9).clamp(4, 24);
                let mut b = vec![label("VRAM")];
                b.extend(bar(frac, w, color));
                lines.push(Line::from(b));
                let text = trf!("{} of {} free", "{} di {} liberi", size(used << 20), size(free << 20));
                lines.push(Line::from(vec![label(""), sp(text, st(DIM))]));
            }
            None => lines.push(Line::from(vec![label("VRAM"), sp("—", st(DIM))])),
        }
        let speed = |x: Option<f64>| x.map_or("—".to_string(), |t| format!("{t:.1} t/s"));
        lines.push(Line::from(vec![label("pp512"), sp(speed(r.speed.map(|s| s.0)), bold(SRV))]));
        lines.push(Line::from(vec![label("tg128"), sp(speed(r.speed.map(|s| s.1)), bold(SLOT))]));
        lines.push(Line::default());
        let status = match r.step {
            Step::Waiting => sp(tr!("· waiting", "· in attesa"), st(DIM)),
            Step::Fitting => {
                sp(format!("{} {}", spinner(), tr!("estimating the memory…", "stima della memoria…")), st(LOAD))
            }
            Step::Measuring => sp(format!("{} benchmark… {}", spinner(), clip(&self.last, 40)), st(WARN)),
            Step::Done if !r.error.is_empty() && !r.fits => sp(format!("✖ {}", r.error), st(ERR)),
            Step::Done if !r.error.is_empty() => sp(trf!("⚠ it fits, but {}", "⚠ entra, ma {}", r.error), st(WARN)),
            Step::Done => sp(tr!("✓ ready", "✓ pronto"), bold(OK)),
        };
        lines.push(Line::from(status));
        lines
    }
}

impl Drop for Tune {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed); // leaving the screen stops llama-bench
    }
}

impl Screen for Tune {
    fn title(&self) -> String {
        trf!("optimize · {}", "ottimizza · {}", fname(&ps(&self.model)))
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        if self.running() {
            return vec![
                (KeyCode::Right, "←→", tr!("pick", "scegli")),
                (KeyCode::Esc, "esc", tr!("cancel", "annulla")),
            ];
        }
        vec![
            (KeyCode::Right, "←→", tr!("pick", "scegli")),
            (KeyCode::Enter, tr!("enter", "invio"), tr!("save the presets", "salva i preset")),
            (KeyCode::Char('a'), "a", tr!("save and start", "salva e avvia")),
            (KeyCode::Char('r'), "r", tr!("again", "ripeti")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let cmd = self.command(ctx);
        // the cards as tall as the longest one, the command right under them
        let card_w = area.width.saturating_sub(2) / 3;
        let text_w = card_w.saturating_sub(4);
        let card_rows = self.rows.iter().map(|r| wrapped(&self.card_lines(r, text_w), text_w)).max().unwrap_or(0);
        let [head, cards, cmd_area, _] = Layout::vertical([
            Constraint::Length(4),
            Constraint::Length(card_rows + 2),
            Constraint::Length(command_height(&cmd, area.width, 5)),
            Constraint::Fill(1),
        ])
        .areas(area);
        f.render_widget(Paragraph::new(self.header(ctx)).wrap(Wrap { trim: true }), head);
        let slots = Layout::horizontal([Constraint::Fill(1); 3]).spacing(1).split(cards);
        self.cards = slots.to_vec();
        for (i, (r, slot)) in self.rows.iter().zip(slots.iter()).enumerate() {
            let selected = i == self.sel;
            let color = r.tier.color();
            let title = format!(" {} ", r.tier.name());
            let title_style = if selected { bold(BG).bg(rgb(color)) } else { bold(color) };
            let border = if selected { color } else { DIM };
            let mut blk = block(title, title_style, border);
            blk = blk.border_type(if selected { BorderType::Thick } else { BorderType::Rounded });
            let inner = blk.inner(*slot);
            let lines = self.card_lines(r, inner.width);
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(blk), *slot);
        }
        let title = trf!("command · {}", "comando · {}", self.rows[self.sel].tier.name());
        command_panel(f, cmd_area, &title, &cmd);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if let Ev::Answer(config::ALREADY, Answer::Pick(i)) = ev {
            let p = self.rows[self.sel].preset.clone();
            return config::on_already(ctx, *i, &self.model, &p);
        }
        if let Ev::Answer("replace", a) = ev {
            if *a != Answer::Yes {
                return Act::None;
            }
            self.store(ctx);
            return self.after_save(ctx);
        }
        if let Some(p) = click(ev)
            && let Some(i) = self.cards.iter().position(|r| r.contains(p))
        {
            self.sel = i;
            return Act::None;
        }
        match key(ev) {
            Some(KeyCode::Left) => self.sel = self.sel.saturating_sub(1),
            Some(KeyCode::Right | KeyCode::Tab) => self.sel = (self.sel + 1).min(TIERS.len() - 1),
            Some(KeyCode::Enter) => {
                self.ask_save(false, ctx);
            }
            Some(KeyCode::Char('a')) => {
                if self.ask_save(true, ctx) {
                    return self.after_save(ctx);
                }
            }
            Some(KeyCode::Char('r')) if !self.running() => {
                self.plan(ctx);
                self.run();
            }
            _ => return Act::Pass,
        }
        Act::None
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if !std::mem::replace(&mut self.warned, true) {
            ctx.refresh_devices();
            warn_others(ctx);
        }
        let Some(t) = self.task.as_mut() else { return Act::None };
        let msgs = t.poll();
        let done = t.done;
        for m in msgs {
            match m {
                Msg::Step(i, s) => self.rows[i].step = s,
                Msg::Fitted(i, Ok((p, vram))) => {
                    let r = &mut self.rows[i];
                    r.preset = p;
                    r.vram = vram;
                    r.fits = true;
                }
                Msg::Fitted(i, Err(e)) => {
                    let r = &mut self.rows[i];
                    r.error = e;
                    r.step = Step::Done;
                }
                Msg::Measured(i, res) => {
                    let r = &mut self.rows[i];
                    r.step = Step::Done;
                    match res {
                        Ok(s) => r.speed = Some(s),
                        Err(e) => r.error = trf!("benchmark failed: {e}", "benchmark non riuscito: {e}"),
                    }
                }
                Msg::Line(l) => self.last = l,
            }
        }
        if done {
            self.task = None;
            crate::tui::notify(tr!("optimization finished", "ottimizzazione finita"));
        }
        Act::None
    }
}

impl Tune {
    /// After saving with `a`: start the server with the chosen tier.
    fn after_save(&mut self, ctx: &mut Ctx) -> Act {
        let launch = self.launch_after_save;
        self.launch_after_save = false;
        if !launch {
            return Act::None;
        }
        let p = self.rows[self.sel].preset.clone();
        config::start(ctx, &self.model, &p)
    }
}

/// Measuring with other servers running here: they hold VRAM and share the GPU (B19).
pub(crate) fn warn_others(ctx: &mut Ctx) {
    let n = ctx.others_running(None);
    if n > 0 {
        let msg = trf!(
            "⚠ {n} other server(s) running here: they use VRAM and the GPU, the results come out lower",
            "⚠ {n} altri server attivi qui: usano VRAM e GPU, i risultati vengono più bassi"
        );
        ctx.toast(msg, WARN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::tests::{Harness, ctx};

    /// R4-6: the command is made once per preset, not at every frame: making it writes the preset's
    /// key file, and draw doesn't touch the disk. The keys never show.
    #[test]
    fn the_command_is_not_made_again_at_every_frame() {
        let dir = std::env::temp_dir().join(format!("corral-r4-tune-{}", std::process::id()));
        let m = dir.join("R4Tune-Q4_K_M.gguf");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&m, b"GGUF r4").unwrap();
        let mut c = ctx();
        let mut keys = preset::Keys::default();
        keys.general.push("r4tunegeneralkey".into());
        keys.add("r4phone").unwrap();
        preset::set_keys(&mut c.state, &m, "default", &keys);
        let path = preset::key_file(&keys, false).unwrap();
        let mut h = Harness::new(Box::new(Tune::new(&c, &m)), c);
        let screen = h.draw();
        assert!(!screen.contains("r4tunegeneralkey") && !screen.contains(&keys.clients[0].1[..12]), "{screen}");
        std::fs::remove_file(&path).unwrap();
        h.draw();
        assert!(!path.exists(), "the second frame wrote {} again", path.display());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
