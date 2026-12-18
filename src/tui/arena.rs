//! The arena: one prompt to 2-4 running models at once, the answers streamed side by side with
//! their numbers (see `crate::arena`). The contenders come from what runs now: single servers, a
//! router's models, a host's servers; a model that isn't running can be started from here.

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::dashboard::copy;
use super::widgets::*;
use super::{Act, Answer as Reply, Ctx, Ev, Key, Screen, Task};
use crate::arena::{self, Answer, MOST, Msg, Options, Target};
use crate::common::*;

pub struct Arena {
    contenders: Vec<Target>,
    answers: Vec<Answer>,
    views: Vec<ScrollView>, // one per answer: it follows the end until scrolled back
    totals: Vec<usize>,     // rows each answer took at the last draw
    panes: Vec<Rect>,       // where each answer was drawn (clicks)
    sel: usize,             // the answer the keys act on
    prompt: String,
    opts: Options,
    task: Option<Task<(usize, Msg)>>,
    slots: Vec<usize>,    // the running task's targets -> contenders
    offered: Vec<Target>, // rows of the open "add" chooser
    loading: Option<Task<Result<(), String>>>,
    pick_after: bool, // back from starting a model: offer the contenders again
}

impl Arena {
    /// The contenders start as the first ready ones of what runs now (at most `MOST`).
    pub fn new(ctx: &Ctx) -> Self {
        let ready = arena::offers(&arena::seen(&ctx.servers)).into_iter().filter(|t| t.state.is_empty());
        Self::with(ready.take(MOST).collect())
    }

    pub fn with(contenders: Vec<Target>) -> Self {
        let n = contenders.len();
        Self {
            contenders,
            answers: vec![Answer::default(); n],
            views: (0..n).map(|_| view()).collect(),
            totals: vec![0; n],
            panes: vec![],
            sel: 0,
            prompt: String::new(),
            opts: Options::default(),
            task: None,
            slots: vec![],
            offered: vec![],
            loading: None,
            pick_after: false,
        }
    }

    fn running(&self) -> bool {
        self.task.is_some()
    }

    fn ask_prompt(&self, ctx: &mut Ctx) {
        let hint = tr!("the same prompt goes to every contender", "lo stesso prompt va a tutti i contendenti");
        ctx.ask("prompt", Modal::prompt(tr!("prompt", "prompt"), hint, &self.prompt));
    }

    /// The prompt to every contender.
    fn go(&mut self, ctx: &mut Ctx) {
        if self.contenders.is_empty() {
            return ctx.error(tr!("no contenders: n adds one", "nessun contendente: n ne aggiunge uno"));
        }
        if self.prompt.trim().is_empty() {
            return self.ask_prompt(ctx);
        }
        self.stop();
        let mut targets = vec![];
        self.slots.clear();
        for (i, t) in self.contenders.iter().enumerate() {
            self.views[i] = view();
            match arena::refreshed(t, &ctx.servers) {
                Some(t) => {
                    self.answers[i] = Answer::asked();
                    self.slots.push(i);
                    targets.push(t);
                }
                None => {
                    let gone = tr!("its server isn't running any more", "il suo server non è più attivo");
                    self.answers[i] = Answer { end: Some(Err(gone.into())), ..Answer::default() };
                }
            }
        }
        if targets.is_empty() {
            return;
        }
        let (opts, prompt) = (self.opts.clone(), self.prompt.clone());
        self.task = Some(Task::spawn(move |tx| arena::run(&targets, &opts, &prompt, &tx)));
    }

    /// Stop the answers under way (the requests close, and the servers stop generating).
    fn stop(&mut self) {
        if self.task.take().is_none() {
            return;
        }
        for a in self.answers.iter_mut().filter(|a| a.running()) {
            a.end = Some(Err(tr!("stopped", "fermata").into()));
        }
    }

    fn offer(&mut self, ctx: &mut Ctx) {
        if self.contenders.len() >= MOST {
            return ctx.toast(trf!("{MOST} contenders at most", "al massimo {MOST} contendenti"), WARN);
        }
        let taken = |t: &Target| self.contenders.iter().any(|c| c.base == t.base && c.model == t.model);
        self.offered = arena::offers(&arena::seen(&ctx.servers)).into_iter().filter(|t| !taken(t)).collect();
        let mut rows: Vec<Vec<_>> = self
            .offered
            .iter()
            .map(|t| {
                let state = if t.state.is_empty() {
                    sp(tr!("ready", "pronto"), st(OK))
                } else if t.state == "unloaded" {
                    sp(tr!("unloaded: loads now", "non caricato: lo carico ora"), st(WARN))
                } else {
                    sp(t.state.clone(), st(WARN))
                };
                vec![sp(t.label.clone(), bold(FG)), state]
            })
            .collect();
        rows.push(vec![
            sp(tr!("start a local model…", "avvia un modello locale…"), st(CYAN)),
            sp(tr!("then add it here", "poi aggiungilo qui"), st(DIM)),
        ]);
        let head = [tr!("model", "modello"), tr!("state", "stato")];
        ctx.ask("add", Modal::choose(tr!("add a contender", "aggiungi un contendente"), &head, rows, 0));
    }

    fn add(&mut self, i: usize, ctx: &mut Ctx) -> Act {
        let Some(t) = self.offered.get(i).cloned() else {
            if ctx.hw.inst.is_none() {
                ctx.toast(tr!("a llama.cpp install comes first", "serve prima un'installazione di llama.cpp"), WARN);
                return Act::None;
            }
            self.pick_after = true;
            return Act::Push(Box::new(super::models::Models::new(ctx)));
        };
        if t.state == "unloaded" {
            let (base, key, id) = (t.base.clone(), t.key.clone(), t.model.clone());
            self.loading = Some(Task::once(move || crate::router::load(&base, &key, &id)));
            ctx.toast(trf!("loading {}…", "carico {}…", t.model), OK);
        }
        self.contenders.push(t);
        self.answers.push(Answer::default());
        self.views.push(view());
        self.totals.push(0);
        self.sel = self.contenders.len() - 1;
        Act::None
    }

    fn remove(&mut self) {
        if self.contenders.is_empty() {
            return;
        }
        self.stop(); // the running task's indices would point at the wrong ones
        let i = self.sel.min(self.contenders.len() - 1);
        self.contenders.remove(i);
        self.answers.remove(i);
        self.views.remove(i);
        self.totals.remove(i);
        self.sel = self.sel.min(self.contenders.len().saturating_sub(1));
    }

    fn options(&self, ctx: &mut Ctx) {
        let o = &self.opts;
        let system = if o.system.is_empty() { tr!("none", "nessuno").to_string() } else { clip(&o.system, 40) };
        let temp = o.temperature.map_or(tr!("the server's", "quella del server").to_string(), |t| t.to_string());
        let how = if o.together {
            tr!("all together", "tutti insieme")
        } else {
            tr!("one at a time (fair speeds on one GPU)", "uno alla volta (velocità giuste su una GPU)")
        };
        let rows = vec![
            vec![cell(tr!("system prompt", "prompt di sistema")), sp(system, st(DIM))],
            vec![cell(tr!("temperature", "temperatura")), sp(temp, st(DIM))],
            vec![cell(tr!("max tokens", "token max")), sp(o.max_tokens.to_string(), st(DIM))],
            vec![cell(tr!("run", "esecuzione")), sp(how, st(DIM))],
        ];
        let head = [tr!("option", "opzione"), tr!("value", "valore")];
        ctx.ask("opts", Modal::choose(tr!("options", "opzioni"), &head, rows, 0));
    }

    fn option(&mut self, i: usize, ctx: &mut Ctx) {
        match i {
            0 => {
                let hint = tr!("empty = none", "vuoto = nessuno");
                ctx.ask("system", Modal::prompt(tr!("system prompt", "prompt di sistema"), hint, &self.opts.system));
            }
            1 => {
                let cur = self.opts.temperature.map_or(String::new(), |t| t.to_string());
                let hint = tr!("0 to 5; empty = the server's", "da 0 a 5; vuoto = quella del server");
                ctx.ask("temp", Modal::prompt(tr!("temperature", "temperatura"), hint, &cur));
            }
            2 => {
                let hint = tr!("the longest answer, in tokens", "la risposta più lunga, in token");
                ctx.ask("max", Modal::prompt(tr!("max tokens", "token max"), hint, &self.opts.max_tokens.to_string()));
            }
            _ => self.opts.together = !self.opts.together,
        }
    }

    fn answer(&mut self, tag: &str, a: &Reply, ctx: &mut Ctx) -> Act {
        match (tag, a) {
            ("prompt", Reply::Text(t)) if !t.trim().is_empty() => {
                self.prompt = t.clone();
                self.go(ctx);
            }
            ("add", Reply::Pick(i)) => return self.add(*i, ctx),
            ("opts", Reply::Pick(i)) => self.option(*i, ctx),
            ("system", Reply::Text(t)) => self.opts.system = t.clone(),
            ("temp", Reply::Text(t)) => match arena::temperature(t) {
                Ok(v) => self.opts.temperature = v,
                Err(e) => ctx.error(e),
            },
            ("max", Reply::Text(t)) => match arena::max_tokens(t) {
                Ok(v) => self.opts.max_tokens = v,
                Err(e) => ctx.error(e),
            },
            _ => {}
        }
        Act::None
    }

    fn save(&self, ctx: &mut Ctx) {
        if self.answers.iter().all(|a| a.started.is_none()) {
            return ctx.toast(
                tr!("nothing to save yet: enter sends a prompt", "niente da salvare: invio manda un prompt"),
                WARN,
            );
        }
        let rows: Vec<(Target, Answer)> = self.contenders.iter().cloned().zip(self.answers.iter().cloned()).collect();
        match arena::save(&arena::markdown(&stamp(), &self.prompt, &self.opts, &rows)) {
            Ok(p) => ctx.toast(trf!("✓ saved to {}", "✓ salvato in {}", short(&ps(&p))), OK),
            Err(e) => ctx.error(e),
        }
    }

    /// The panes: side by side while each gets 32 columns, else two per row.
    fn layout(&self, area: Rect) -> Vec<Rect> {
        let n = self.contenders.len().max(1);
        let per_row = if n <= 2 || area.width / n as u16 >= 32 { n } else { 2 };
        let rows = n.div_ceil(per_row);
        let lines = Layout::vertical(vec![Constraint::Fill(1); rows]).split(area);
        let mut out = vec![];
        for (r, line) in lines.iter().enumerate() {
            let here = (n - r * per_row).min(per_row);
            out.extend(
                Layout::horizontal(vec![Constraint::Fill(1); per_row]).spacing(1).split(*line).iter().take(here),
            );
        }
        out
    }

    fn draw_top(&self, f: &mut Frame, area: Rect) {
        let o = &self.opts;
        let temp = o.temperature.map_or(tr!("server's", "del server").to_string(), |t| t.to_string());
        let how =
            if o.together { tr!("all together", "tutti insieme") } else { tr!("one at a time", "uno alla volta") };
        let mut opts = trf!(
            "temperature {temp} · max {} tokens · {how}",
            "temperatura {temp} · max {} token · {how}",
            o.max_tokens
        );
        if !o.system.is_empty() {
            opts += &trf!(" · system: {}", " · sistema: {}", clip(&o.system, 40));
        }
        let first = if self.prompt.is_empty() {
            sp(tr!("enter: write the prompt", "invio: scrivi il prompt"), st(CYAN))
        } else {
            sp(format!("› {}", self.prompt.replace('\n', " ")), bold(CYAN))
        };
        let lines = vec![Line::from(first), Line::from(sp(opts, st(DIM)))];
        f.render_widget(Paragraph::new(lines).block(panel("arena", SIDE)), area);
    }

    fn draw_pane(&mut self, f: &mut Frame, i: usize, r: Rect, best: (Option<usize>, Option<usize>), ctx: &Ctx) {
        let t = &self.contenders[i];
        let a = &self.answers[i];
        // a router's model being loaded: what its server says now
        let now = arena::offers(&arena::seen(&ctx.servers));
        let state = now.iter().find(|o| o.server == t.server && o.model == t.model).map_or("", |o| o.state.as_str());
        let mut title = format!("{} {}", i + 1, t.label);
        if !state.is_empty() {
            title += &format!(" · {state}");
        }
        let selected = i == self.sel;
        let blk = if selected { lit(&title, SIDE) } else { panel(&title, FG) };
        let inner = blk.inner(r);
        f.render_widget(blk, r);
        let stats = stats(a, i, best);
        let stats_h = (stats.len() as u16).min(inner.height);
        let [body, foot] = Layout::vertical([Constraint::Fill(1), Constraint::Length(stats_h)]).areas(inner);
        let w = body.width.saturating_sub(1) as usize; // the scrollbar
        let mut lines: Vec<Line> = vec![];
        for l in fold(&a.thinking, w) {
            lines.push(Line::from(sp(l, st(FAINT))));
        }
        if !a.thinking.is_empty() && !a.text.is_empty() {
            lines.push(Line::default());
        }
        for l in fold(&a.text, w) {
            lines.push(Line::from(sp(l, st(FG))));
        }
        self.totals[i] = lines.len();
        let range = self.views[i].range(r, body, lines.len());
        f.render_widget(Paragraph::new(lines[range].to_vec()), body);
        self.views[i].scrollbar(f, body, lines.len());
        f.render_widget(Paragraph::new(stats), foot);
    }
}

/// An answer's scroll: no filter (it's one answer), no pause (it ends by itself).
fn view() -> ScrollView {
    let mut v = ScrollView::default();
    v.filterable = false;
    v
}

/// `text` in lines of `w` columns: its own line breaks kept, words wrapped, a longer word cut.
fn fold(text: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut out = vec![];
    if text.is_empty() {
        return out;
    }
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split(' ') {
            let mut word = word.to_string();
            loop {
                let room = if line.is_empty() { w } else { w.saturating_sub(len(&line) + 1) };
                if len(&word) <= room {
                    if !line.is_empty() {
                        line.push(' ');
                    }
                    line += &word;
                    break;
                }
                if line.is_empty() {
                    // a word longer than the line: cut it
                    let head: String = word.chars().take(w).collect();
                    word = word.chars().skip(w).collect();
                    out.push(head);
                } else {
                    out.push(std::mem::take(&mut line));
                }
            }
        }
        out.push(line);
    }
    out
}

/// The numbers under an answer (two short lines: the panes are narrow).
fn stats(a: &Answer, i: usize, (fast, quick): (Option<usize>, Option<usize>)) -> Vec<Line<'static>> {
    let first = a.first.map_or("—".into(), arena::secs);
    match &a.end {
        None if a.started.is_none() => vec![Line::from(sp(tr!("not asked yet", "non ancora interrogato"), st(DIM)))],
        None if a.first.is_none() => vec![Line::from(sp(
            trf!("{} waiting for the first token…", "{} in attesa del primo token…", spinner()),
            st(WARN),
        ))],
        None => vec![
            Line::from(sp(trf!("{} first token {first}", "{} primo token {first}", spinner()), st(WARN))),
            Line::from(sp(
                trf!("{:.1} tok/s · {} tokens", "{:.1} tok/s · {} token", a.live_tps(), a.pieces),
                bold(WARN),
            )),
        ],
        Some(Ok(e)) => {
            let star = |b: Option<usize>| if b == Some(i) { " ★" } else { "" };
            let mut second = vec![sp(
                trf!("{} tokens · {}", "{} token · {}", e.tokens, arena::finish_label(&e.finish)),
                st(if e.finish == "length" { WARN } else { DIM }),
            )];
            if let Some((n, ok)) = e.drafted.filter(|d| d.0 > 0) {
                second.push(sp(trf!(" · draft {}%", " · draft {}%", ok * 100 / n), st(DIM)));
            }
            vec![
                Line::from(vec![
                    sp(trf!("✓ first token {first}", "✓ primo token {first}"), bold(OK)),
                    sp(star(quick), bold(WOOL)),
                ]),
                Line::from(vec![sp(format!("{:.1} tok/s", e.tps), bold(SLOT)), sp(star(fast), bold(WOOL))]),
                Line::from(second),
            ]
        }
        Some(Err(e)) => vec![Line::from(sp(format!("✖ {e}"), bold(ERR)))],
    }
}

impl Screen for Arena {
    fn title(&self) -> String {
        "arena".into()
    }

    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        let mut k = vec![(KeyCode::Enter, tr!("enter", "invio"), "prompt")];
        if self.running() {
            k.push((KeyCode::Char('s'), "s", tr!("stop", "ferma")));
        } else if !self.prompt.is_empty() {
            k.push((KeyCode::Char('r'), "r", tr!("again", "ripeti")));
        }
        k.extend([
            (KeyCode::Char('n'), "n", tr!("add", "aggiungi")),
            (KeyCode::Char('x'), "x", tr!("remove", "togli")),
            (KeyCode::Char('c'), "c", tr!("copy", "copia")),
            (KeyCode::Char('e'), "e", tr!("save .md", "salva .md")),
            (KeyCode::Char('t'), "t", tr!("options", "opzioni")),
            (KeyCode::Esc, "esc", tr!("back", "indietro")),
        ]);
        k
    }

    fn more_keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![
            (KeyCode::Tab, "tab ←→", tr!("next answer", "risposta successiva")),
            (KeyCode::Up, "↑↓ pgup/dn", tr!("scroll the answer", "scorri la risposta")),
        ]
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let [top, rest] = Layout::vertical([Constraint::Length(4), Constraint::Fill(1)]).areas(area);
        self.draw_top(f, top);
        if self.contenders.is_empty() {
            let t = vec![
                Line::from(sp(tr!("no contenders yet", "ancora nessun contendente"), bold(WARN))),
                Line::default(),
                Line::from(sp(
                    tr!(
                        "n adds one: a running server, a model of a running router, a host's server, or a local model to start",
                        "n ne aggiunge uno: un server attivo, un modello di un router attivo, un server di un host, o un modello locale da avviare"
                    ),
                    st(FG),
                )),
            ];
            let p = Paragraph::new(t).wrap(ratatui::widgets::Wrap { trim: true }).block(panel("", DIM));
            f.render_widget(p, rest);
            self.panes.clear();
            return;
        }
        self.panes = self.layout(rest);
        let best = arena::best(&self.answers);
        for (i, r) in self.panes.clone().into_iter().enumerate() {
            self.draw_pane(f, i, r, best, ctx);
        }
    }

    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act {
        if let Ev::Answer(tag, a) = ev {
            return self.answer(tag, a, ctx);
        }
        if let Some(p) = click(ev)
            && let Some(i) = self.panes.iter().position(|r| r.contains(p))
        {
            self.sel = i;
            return Act::None;
        }
        let n = self.contenders.len();
        // the wheel scrolls the answer under the pointer, the keys the selected one
        let under = wheel(ev).and_then(|(_, p)| self.panes.iter().position(|r| r.contains(p)));
        if n > 0 && !matches!(key(ev), Some(KeyCode::Char(' '))) {
            let i = under.unwrap_or(self.sel).min(n - 1);
            if self.views[i].on(ev, self.totals[i], ctx) {
                return Act::None;
            }
        }
        match key(ev) {
            Some(KeyCode::Enter) => self.ask_prompt(ctx),
            Some(KeyCode::Char('r')) if !self.running() => self.go(ctx),
            Some(KeyCode::Char('s')) => self.stop(),
            Some(KeyCode::Char('n')) => self.offer(ctx),
            Some(KeyCode::Char('x')) => self.remove(),
            Some(KeyCode::Char('t')) => self.options(ctx),
            Some(KeyCode::Char('e')) => self.save(ctx),
            Some(KeyCode::Char('c')) => match self.answers.get(self.sel).map(Answer::copy_text) {
                Some(text) if !text.trim().is_empty() => copy(ctx, &text),
                _ => ctx.toast(tr!("no answer to copy here", "nessuna risposta da copiare qui"), WARN),
            },
            Some(KeyCode::Tab | KeyCode::Right) if n > 0 => self.sel = (self.sel + 1) % n,
            Some(KeyCode::BackTab | KeyCode::Left) if n > 0 => self.sel = (self.sel + n - 1) % n,
            _ => return Act::Pass,
        }
        Act::None
    }

    fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if let Some(t) = self.task.as_mut() {
            for (i, m) in t.poll() {
                if let Some(a) = self.slots.get(i).and_then(|&c| self.answers.get_mut(c)) {
                    a.apply(m);
                }
            }
            if t.done {
                self.task = None;
                for a in self.answers.iter_mut().filter(|a| a.running()) {
                    a.end = Some(Err(tr!("interrupted", "interrotta").into()));
                }
            }
        }
        if let Some(Err(e)) = super::answer(&mut self.loading) {
            ctx.error(e);
        }
        Act::None
    }

    fn resume(&mut self, ctx: &mut Ctx) {
        if std::mem::take(&mut self.pick_after) {
            self.offer(ctx); // the model just started is among them now
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::tests::{sse, sse_server};
    use crate::tui::tests::{Harness, ctx};

    fn contender(label: &str, base: &str) -> Target {
        Target { label: label.into(), base: base.into(), ..Target::default() }
    }

    #[test]
    fn answers_side_by_side_with_their_numbers() {
        let (a, bodies) = sse_server("200 OK", sse(&["Ciao ", "da A"], "stop", 31.0));
        let (b, _) = sse_server("200 OK", sse(&["Salve da B"], "length", 12.0));
        let arena = Arena::with(vec![contender("alfa", &a), contender("beta", &b)]);
        let mut h = Harness::new(Box::new(arena), ctx());
        assert!(h.draw().contains("invio: scrivi il prompt"), "{}", h.draw());
        h.key(KeyCode::Char('t')).key(KeyCode::Down).key(KeyCode::Enter); // temperature
        h.ctrl('u').typed("0.3").key(KeyCode::Enter);
        h.key(KeyCode::Enter).typed("saluta").key(KeyCode::Enter);
        h.tick_until(|h| h.draw().contains("Salve da B") && h.draw().contains("31.0 tok/s"));
        let screen = h.draw();
        assert!(screen.contains("Ciao da A") && screen.contains("1 alfa") && screen.contains("2 beta"), "{screen}");
        assert!(screen.contains("length (max token)") && screen.contains("★"), "{screen}");
        assert!(screen.contains("temperatura 0.3"), "{screen}");
        let sent = bodies.recv().unwrap();
        assert!(sent.contains("\"temperature\":0.3") && sent.contains("saluta"), "{sent}");
        h.key(KeyCode::Char('c'));
        assert!(h.toasts().iter().any(|t| t.contains("Ciao da A")), "{:?}", h.toasts());
        h.key(KeyCode::Char('e'));
        let saved = h.toasts().into_iter().find(|t| t.contains("salvato in")).expect("saved");
        assert!(saved.contains("arena-"), "{saved}");
        let files = std::fs::read_dir(arena::export_dir()).unwrap().flatten();
        let mine = files.filter_map(|e| std::fs::read_to_string(e.path()).ok()).find(|md| md.contains("| beta |"));
        assert!(mine.is_some_and(|md| md.contains("Salve da B") && md.contains("saluta")));
        // again, one at a time; then one contender less
        h.key(KeyCode::Char('t')).key(KeyCode::End).key(KeyCode::Enter);
        assert!(h.draw().contains("uno alla volta"), "{}", h.draw());
        h.key(KeyCode::Char('r'));
        h.tick_until(|h| h.draw().matches("primo token").count() == 2 && !h.draw().contains("attesa"));
        h.key(KeyCode::Tab).key(KeyCode::Char('x'));
        let screen = h.draw();
        assert!(screen.contains("1 alfa") && !screen.contains("beta"), "{screen}");
    }

    #[test]
    fn errors_and_nothing_running() {
        let (bad, _) = sse_server("404 X", r#"{"error":{"message":"model not found"}}"#.into());
        let mut h = Harness::new(Box::new(Arena::with(vec![contender("rotto", &bad)])), ctx());
        h.key(KeyCode::Char('c'));
        assert!(h.toasts().iter().any(|t| t.contains("nessuna risposta")), "{:?}", h.toasts());
        h.key(KeyCode::Char('e'));
        assert!(h.toasts().iter().any(|t| t.contains("niente da salvare")), "{:?}", h.toasts());
        h.key(KeyCode::Char('r')); // no prompt yet: it asks for one
        assert!(h.modal_open());
        h.typed("ciao").key(KeyCode::Enter);
        h.tick_until(|h| h.draw().contains("HTTP 404: model not found"));
        // a gone server's contender, and the chooser with nothing running but "start a model"
        let gone = Target { server: 99, ..contender("sparito", "http://127.0.0.1:1") };
        let mut h = Harness::new(Box::new(Arena::with(vec![gone])), ctx());
        h.key(KeyCode::Enter).typed("ciao").key(KeyCode::Enter);
        assert!(h.draw().contains("non è più attivo"), "{}", h.draw());
        h.key(KeyCode::Char('x'));
        assert!(h.draw().contains("ancora nessun contendente"), "{}", h.draw());
        h.key(KeyCode::Char('n'));
        assert!(h.draw().contains("avvia un modello locale"), "{}", h.draw());
        h.key(KeyCode::Enter);
        assert_eq!(h.depth(), 2, "the models screen, to start one");
        h.key(KeyCode::Esc);
        assert!(h.modal_open(), "back: the chooser again");
    }

    #[test]
    fn four_panes_fold_to_two_rows_when_narrow() {
        let four: Vec<Target> = (1..=4).map(|i| contender(&format!("m{i}"), "http://x")).collect();
        let arena = Arena::with(four);
        let narrow = arena.layout(Rect::new(0, 0, 100, 30));
        assert_eq!((narrow[0].y, narrow[2].y > narrow[0].y), (0, true));
        let wide = arena.layout(Rect::new(0, 0, 160, 30));
        assert!(wide.iter().all(|r| r.y == 0));
        assert_eq!(fold("ab cd\nefghij", 4), ["ab", "cd", "efgh", "ij"]);
        assert!(fold("", 4).is_empty());
    }
}
