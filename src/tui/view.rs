//! What the dashboards of one server and of a router share: `ServerView`, the part of a screen
//! that shows one running server. Its footer keys, the keys s t o c f r v [ ] / space and the log's,
//! Esc/q/b (back: the server keeps running, never a stop), Ctrl+C (stop, after a question whose
//! answer starts on No), the log panel and the test prompt's answer. A screen embeds one and adds
//! its own keys; the control room will host several.
//!
//! Arrows: they move the selection where the screen has a list (the router's models) and scroll
//! the log where it doesn't (`log.arrows`). PgUp/PgDn/Home/End and the wheel over the log always
//! scroll the log, in both.

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;

use super::dashboard::{Servers, Test, background, copy, log_panel, open, screen_of};
use super::widgets::*;
use super::{Act, Answer, Ctx, Ev, Key};
use crate::common::*;
use crate::server::Server;

pub struct ServerView {
    pub id: u64,      // the server's Server::id
    pub name: String, // its alias or profile, for the breadcrumb
    pub log: ScrollView,
    pub test: Option<Test>,
}

impl ServerView {
    pub fn new(id: u64, name: &str) -> Self {
        Self { id, name: name.into(), log: ScrollView::default(), test: None }
    }

    pub fn idx(&self, ctx: &Ctx) -> Option<usize> {
        ctx.servers.iter().position(|s| s.id == self.id)
    }

    pub fn server<'a>(&self, ctx: &'a Ctx) -> Option<&'a Server> {
        ctx.servers.iter().find(|s| s.id == self.id)
    }

    /// Drop the server from the list (it has ended: nothing left to show).
    pub fn forget(&self, ctx: &mut Ctx) {
        ctx.servers.retain(|s| s.id != self.id);
    }

    /// The footer: the screen's `own` keys first, then the shared ones.
    pub fn keys(&self, ctx: &Ctx, own: Vec<Key>) -> Vec<Key> {
        let Some(s) = self.server(ctx) else { return vec![] };
        let mut k = own;
        if s.running() {
            k.extend([
                (KeyCode::Char('s'), "s", if s.stops == 0 { tr!("stop", "ferma") } else { "kill" }),
                (KeyCode::Char('t'), "t", tr!("try", "prova")),
                (KeyCode::Char('o'), "o", "browser"),
                (KeyCode::Char('c'), "c", tr!("copy URL", "copia URL")),
            ]);
        } else {
            k.push((KeyCode::Char('m'), "m", "menu"));
        }
        k.extend([
            (KeyCode::Char('f'), "f", if s.dash.only_warn { tr!("all", "tutto") } else { "warning" }),
            (KeyCode::Char('/'), "/", tr!("search", "cerca")),
            (
                KeyCode::Char(' '),
                tr!("space", "spazio"),
                if self.log.paused { tr!("resume", "riprendi") } else { tr!("pause", "pausa") },
            ),
        ]);
        let esc = if self.test.is_some() { tr!("close the try", "chiudi prova") } else { tr!("back", "indietro") };
        k.push((KeyCode::Esc, "esc", esc));
        k
    }

    /// The shared keys the footer has no room for (the ? window).
    pub fn more_keys(&self, ctx: &Ctx) -> Vec<Key> {
        let local = self.server(ctx).is_some_and(|s| s.host().is_none());
        let mut k =
            vec![(KeyCode::Char('b'), "b", tr!("back, the server keeps running", "indietro, il server resta attivo"))];
        if local {
            k.push((
                KeyCode::Char('r'),
                "r",
                tr!("restart (applies the saved preset)", "riavvia (applica il preset salvato)"),
            ));
        }
        k.extend([
            (KeyCode::Char('v'), "v", tr!("control room", "sala controllo")),
            (
                KeyCode::Char('['),
                "[ ]",
                tr!("previous / next server's dashboard", "dashboard del server precedente / successivo"),
            ),
            (KeyCode::PageUp, tr!("pgup/pgdn", "pgsu/pggiù"), tr!("scroll the log", "scorri il log")),
            (
                KeyCode::Home,
                tr!("home/end", "home/fine"),
                tr!("the log's start / end (follow)", "inizio / fine del log (segui)"),
            ),
            (KeyCode::Null, "ctrl+c", tr!("stop the server (asks)", "ferma il server (chiede)")),
        ]);
        k
    }

    /// The log panel of the server in `area`.
    pub fn draw_log(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        if let Some(s) = self.server(ctx) {
            self.pull(s);
            log_panel(f, area, &s.dash, &mut self.log);
        }
    }

    /// The dashboard keeps the log's position, pause and filter (its lines move the view while
    /// it's held): the view starts from them...
    fn pull(&mut self, s: &Server) {
        (self.log.back, self.log.paused, self.log.filter) = (s.dash.scroll, s.dash.paused, s.dash.search.clone());
    }

    /// ...and gives them back.
    fn push(&self, s: &mut Server) {
        s.dash.search = self.log.filter.clone();
        if self.log.held() {
            (s.dash.scroll, s.dash.paused) = (self.log.back, self.log.paused);
            s.dash.scroll(0); // within the lines the filter shows
        } else {
            s.dash.follow();
        }
    }

    /// The keys and answers both dashboards share. None = not one of them: the screen goes on.
    pub fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Option<Act> {
        let Some(i) = self.idx(ctx) else { return Some(Act::Pop) };
        let running = ctx.servers[i].running();
        let local = ctx.servers[i].host().is_none();
        // the log
        self.pull(&ctx.servers[i]);
        let total = ctx.servers[i].dash.lines.iter().filter(|l| ctx.servers[i].dash.shown(l)).count();
        if self.log.on(ev, total, ctx) {
            self.push(&mut ctx.servers[i]);
            return Some(Act::None);
        }
        match ev {
            Ev::Answer("stop", Answer::Yes) => {
                ctx.servers[i].stop();
                return Some(Act::None);
            }
            Ev::Answer("restart", Answer::Yes) => {
                if let Err(e) = ctx.restart(self.id) {
                    ctx.error(e);
                }
                return Some(Act::None);
            }
            _ if is_ctrl_c(ev) && running => {
                let s = &ctx.servers[i];
                let q = trf!("stop {}?", "fermo {}?", s.dash.alias());
                ctx.ask("stop", Modal::ask(&q, false));
                return Some(Act::None);
            }
            _ => {}
        }
        if let Some(KeyCode::Char(c @ ('[' | ']'))) = key(ev) {
            return Some(self.cycle(ctx, c == ']'));
        }
        let s = &mut ctx.servers[i];
        match key(ev)? {
            KeyCode::Esc if self.test.is_some() => self.test = None,
            // back: a running server keeps running (only s stops it)
            KeyCode::Esc | KeyCode::Char('q' | 'b') if running => return Some(background(ctx, i)),
            KeyCode::Esc | KeyCode::Char('q') => {
                self.forget(ctx);
                return Some(Act::Pop);
            }
            KeyCode::Char('m') if !running => {
                self.forget(ctx);
                return Some(Act::Home);
            }
            KeyCode::Char('s') if running => s.stop(),
            KeyCode::Char('o') if running => {
                let url = s.base.clone();
                open(ctx, &url);
            }
            KeyCode::Char('c') if running => {
                let url = format!("{}/v1", s.base);
                copy(ctx, &url);
            }
            KeyCode::Char('f') => {
                s.dash.only_warn = !s.dash.only_warn;
                s.dash.scroll = 0;
            }
            KeyCode::Char('r') if local => {
                let q = trf!(
                    "restart {} with its saved preset? (requests in progress are cut)",
                    "riavvio {} col preset salvato? (le richieste in corso si interrompono)",
                    s.dash.alias()
                );
                ctx.ask("restart", Modal::ask(&q, false));
            }
            KeyCode::Char('v') => return Some(Act::Push(Box::new(Servers::new()))),
            _ => return None,
        }
        Some(Act::None)
    }

    /// The dashboard of the next (or previous) running server in place of this one: nothing stops.
    pub fn cycle(&self, ctx: &mut Ctx, forward: bool) -> Act {
        let up: Vec<usize> =
            (0..ctx.servers.len()).filter(|&n| ctx.servers[n].running() || ctx.servers[n].id == self.id).collect();
        let Some(at) = up.iter().position(|&n| ctx.servers[n].id == self.id) else { return Act::None };
        if up.len() < 2 {
            ctx.toast(tr!("no other server is running", "nessun altro server è attivo"), WARN);
            return Act::None;
        }
        let next = if forward { (at + 1) % up.len() } else { (at + up.len() - 1) % up.len() };
        Act::Replace(screen_of(&ctx.servers[up[next]]))
    }

    /// Every frame: the test's answer; back when the server is gone from the list.
    pub fn tick(&mut self, ctx: &mut Ctx) -> Act {
        if let Some(t) = self.test.as_mut() {
            t.poll();
        }
        match self.server(ctx) {
            Some(s) => {
                self.name = s.dash.alias().to_string();
                Act::None
            }
            None => Act::Pop,
        }
    }
}
