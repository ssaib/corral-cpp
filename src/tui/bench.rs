//! The benchmark screen: llama-bench on one model and preset (see `crate::bench`), and the history
//! of that model's quantizations.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};

use super::widgets::{List, key, panel, spinner};
use super::{Act, Ctx, Ev, Key, Screen, Task};
use crate::bench::*;
use crate::common::*;
use crate::installs::Install;
use crate::preset::base_alias;

enum Msg {
    Line(String),
    Done(Result<Record, String>),
}

/// Runs llama-bench for one model + preset and shows the history of that model's quantizations.
pub struct Bench {
    model: PathBuf,
    inst: Option<Install>,
    args: Vec<String>, // what the command line shows
    name: String,      // the preset measured
    preset: Preset,
    task: Option<Task<Msg>>,
    cancel: Arc<AtomicBool>,
    last: String,
    error: String,
    rows: Vec<Record>,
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
            list: List::new(0),
            warned: false,
        };
        b.reload();
        b.run();
        b
    }

    fn reload(&mut self) {
        let base = base_alias(&self.model);
        self.rows = history().into_iter().rev().filter(|r| base_alias(Path::new(&r.model)) == base).collect();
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
                let _ = tx.send(Msg::Line(l));
            };
            // layers on auto are fitted first; the record keeps the preset and the build
            let rec = measure_preset(&inst, &model, &name, &p, &cancel, &mut progress);
            let _ = tx.send(Msg::Done(rec));
        }));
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
        if self.task.is_some() {
            vec![(KeyCode::Esc, "esc", tr!("cancel", "annulla"))]
        } else {
            vec![(KeyCode::Char('r'), "r", tr!("again", "ripeti")), (KeyCode::Esc, "esc", tr!("back", "indietro"))]
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let [top, hist] = Layout::vertical([Constraint::Length(7), Constraint::Fill(1)]).areas(area);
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
        let blk = panel(&format!("benchmark · {}", fname(&ps(&self.model))), LOAD);
        let inner = blk.inner(top);
        f.render_widget(blk, top);
        f.render_widget(Paragraph::new(t).wrap(Wrap { trim: false }), inner);
        let title = tr!(
            "history · same quantizations and settings side by side",
            "storico · stesse quantizzazioni e impostazioni a confronto"
        );
        let blk = panel(title, SLOT);
        let inner = blk.inner(hist);
        f.render_widget(blk, hist);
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
        let head = [
            tr!("date", "data"),
            tr!("model", "modello"),
            tr!("install", "installazione"),
            tr!("parameters", "parametri"),
            "pp512 t/s",
            "tg128 t/s",
        ];
        self.list.draw(f, inner, &head, rows, ctx);
    }

    fn on(&mut self, ev: &Ev, _ctx: &mut Ctx) -> Act {
        if self.list.on(ev).is_some() {
            return Act::None;
        }
        match key(ev) {
            Some(KeyCode::Char('r')) if self.task.is_none() => self.run(),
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
                Msg::Line(l) => self.last = l,
                Msg::Done(Ok(_)) => {
                    self.reload();
                    ctx.toast(tr!("✓ benchmark saved to the history", "✓ benchmark salvato nello storico"), OK);
                    crate::tui::notify(tr!("benchmark finished", "benchmark finito"));
                }
                Msg::Done(Err(e)) => {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
