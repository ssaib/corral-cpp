//! Recent logs (logs/llama-*.log of the servers, logs/build-*.log of the builds) and a viewer for one.

use std::path::PathBuf;
use std::time::SystemTime;

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::widgets::*;
use super::{Act, Ctx, Ev, Key, Screen, Task, answer};
use crate::common::*;

const TAIL: usize = 5000; // lines kept by the viewer
const TAIL_BYTES: u64 = 2 << 20; // read from the end of the file: enough for TAIL lines

fn ago(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).map_or(0, |d| d.as_secs());
    match s {
        0..60 => tr!("now", "ora").into(),
        60..3600 => trf!("{} min ago", "{} min fa", s / 60),
        3600..86400 => trf!("{} h ago", "{} h fa", s / 3600),
        _ => trf!("{} d ago", "{} g fa", s / 86400),
    }
}

pub struct Logs {
    list: List,
    files: Vec<(PathBuf, u64, SystemTime)>,
}

impl Logs {
    pub fn new() -> Self {
        let files = log_files();
        let mut list = List::new(0);
        list.set_len(files.len());
        Self { list, files }
    }
}

impl Screen for Logs {
    fn title(&self) -> String {
        tr!("logs", "log").into()
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::Enter, tr!("enter", "invio"), tr!("open", "apri")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        if self.files.is_empty() {
            let msg = trf!("no logs in {}", "nessun log in {}", logs().display());
            f.render_widget(Paragraph::new(sp(msg, st(DIM))), area);
            return;
        }
        let rows = self
            .files
            .iter()
            .map(|(p, n, t)| vec![sp(fname(&ps(p)).to_string(), bold(FG)), cell(size(*n)), sp(ago(*t), st(DIM))])
            .collect();
        self.list.draw(f, area, &["file", tr!("size", "dimensione"), tr!("modified", "modificato")], rows, ctx);
    }

    fn on(&mut self, ev: &Ev, _ctx: &mut Ctx) -> Act {
        match self.list.on(ev) {
            Some(Hit::Open(i)) => Act::Push(Box::new(Viewer::new(self.files[i].0.clone()))),
            Some(Hit::Moved) => Act::None,
            None => Act::Pass,
        }
    }

    fn resume(&mut self, _ctx: &mut Ctx) {
        let sel = self.list.sel;
        *self = Self::new();
        self.list.sel = sel.min(self.files.len().saturating_sub(1));
    }
}

/// The end of a log (its last `TAIL` lines, read in the background: a log can be huge), opened
/// at the bottom; the shared scrolling keys, / filters, r reads it again.
pub struct Viewer {
    path: PathBuf,
    lines: Vec<(String, String)>, // (line, lowercase for the filter)
    read: Option<Task<Vec<(String, String)>>>,
    view: ScrollView,
}

impl Viewer {
    pub fn new(path: PathBuf) -> Self {
        let mut v = Self { path, lines: vec![], read: None, view: ScrollView::default() };
        v.reload();
        v
    }

    fn reload(&mut self) {
        let path = self.path.clone();
        self.read = Some(Task::once(move || {
            let text = crate::server::read_tail(&path, TAIL_BYTES);
            let all: Vec<&str> = text.lines().collect();
            all[all.len().saturating_sub(TAIL)..].iter().map(|l| (l.to_string(), l.to_lowercase())).collect()
        }));
    }

    fn shown(&self) -> Vec<&(String, String)> {
        self.lines.iter().filter(|(_, low)| self.view.shows(low)).collect()
    }
}

impl Screen for Viewer {
    fn title(&self) -> String {
        fname(&ps(&self.path)).to_string()
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::PageUp, tr!("pgup", "pgsu"), tr!("page up", "pagina su")),
            (KeyCode::PageDown, tr!("pgdn", "pggiù"), tr!("page down", "pagina giù")),
            (KeyCode::Home, "home", tr!("top", "inizio")),
            (KeyCode::End, tr!("end", "fine"), tr!("bottom", "fine")),
            (KeyCode::Char('/'), "/", tr!("filter", "filtra")),
            (KeyCode::Char('r'), "r", tr!("read again", "rileggi")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, _ctx: &Ctx) {
        let shown = self.shown();
        let total = shown.len();
        let mut title = short(&ps(&self.path));
        if self.read.is_some() {
            title = format!("{} {title}", spinner());
        }
        let blk = panel(&format!("{title} {}", self.view.tags(total)), DIM);
        let inner = blk.inner(area);
        let w = inner.width.saturating_sub(1) as usize; // the scrollbar's column
        let lines: Vec<Line> = shown
            .iter()
            .map(|(l, low)| {
                let c = if low.contains("error") || low.contains("failed") {
                    ERR
                } else if low.contains("warn") {
                    WARN
                } else {
                    FG
                };
                Line::from(sp(clip(l, w), st(c)))
            })
            .collect();
        let range = self.view.range(area, inner, total);
        f.render_widget(blk, area);
        f.render_widget(Paragraph::new(lines[range].to_vec()), inner);
        self.view.scrollbar(f, inner, total);
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        let total = self.shown().len();
        if self.view.on(ev, total, ctx) {
            return Act::None;
        }
        match key(ev) {
            Some(KeyCode::Char('r')) if self.read.is_none() => self.reload(),
            _ => return Act::Pass,
        }
        Act::None
    }

    fn tick(&mut self, _ctx: &mut Ctx) -> Act {
        if let Some(lines) = answer(&mut self.read) {
            self.lines = lines;
        }
        Act::None
    }
}
