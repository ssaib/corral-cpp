//! Full-screen terminal UI: one event loop, a stack of screens, modals and toasts.
//!
//! # Adding a screen
//!
//! 1. A struct with the screen's state and widgets (`widgets::List`, `TextInput`, …), and
//!    `impl Screen` for it:
//!    - `title()`: its breadcrumb in the header;
//!    - `keys()`: footer shortcuts; each is a clickable button that sends that key;
//!    - `draw(f, area, ctx)`: render into `area` (between header and footer). Widgets remember
//!      where they were drawn, so mouse hit-testing is just `widget.on(&ev)` later;
//!    - `on(ev, ctx)`: key presses, mouse events and modal answers. Return `Act::Pass` for what
//!      you don't handle: Esc / q / right click then go back, ? shows the keys, Ctrl+C quits;
//!    - `more_keys(ctx)`: keys the footer has no room for, listed by the ? window;
//!    - `tick(ctx)`: every frame while on top: poll your `Task`s here (`answer(&mut task)` for a
//!      one-shot one). Frames come every ~80 ms while a spinner is drawn or a `Task` runs, every
//!      ~300 ms otherwise, and right after every key or click;
//!    - `resume(ctx)`: back on top after the screen above closed (reload what it may have changed).
//! 2. Open it from another screen: `Act::Push(Box::new(MyScreen::new(..)))`.
//! 3. Never block in draw/on/tick, and don't touch the disk in draw: keep what it shows in the
//!    screen and refresh it in `resume` or when it changes. HTTP, processes, downloads and folder
//!    scans go in `Task::spawn(move |tx| …)`, sending progress through `tx`; drain it with
//!    `task.poll()`.
//!    A screen that wants a router to read a model's slots says so in `tick` with
//!    `ctx.watch(..)`: only the screen on top ticks, so the reading stops on every way out.
//! 4. Questions: `ctx.ask("tag", Modal::confirm(..))`; the answer arrives in `on()` as
//!    `Ev::Answer("tag", Answer::…)`. Notices: `ctx.toast(..)`, `ctx.error(..)`.
//! 5. Logic stays outside `tui` (installs, hub, preset, server, dashboard, bench, tune…), with no
//!    ratatui in it: screens call it and draw what it holds, and `corral` commands use it with no
//!    screen at all. What both sides share is in `crate::common`.
//!
//! The terminal is restored on every exit path: normal return, error, and panic (hook below;
//! screens are dropped while unwinding, so the dashboard still stops its server).
//!
//! # Keys
//!
//! A letter means the same on every screen that has that action (in the main menu the letters
//! open its cards):
//! - enter: open, or the row's main action · esc, q, right click: back, never stopping or deleting
//!   anything · Ctrl+C: quit, from every screen (first it asks, when servers of this computer would
//!   stop: the dashboards too, where s stops the server) · ? (F1 where ? explains a parameter): the
//!   keys of the screen;
//! - a start · s stop (a second s kills) · r restart, again, refresh (rename in the lists of named
//!   things) · x remove or delete · n new · e export (in the control room: edit the preset or the
//!   profile) · c copy · o open outside Corral (the browser, a host's own Corral; in the preset
//!   editor and the menu: optimize) · p presets, a profile (in the control room: pin a router's
//!   model) · v the control room · m memory estimate (menu from a dashboard that ended) ·
//!   d details (in the editors: reset to defaults) · f warnings only · / filter · space pause ·
//!   t try (in the arena: its options);
//! - the menu's letters: a start server · o optimize · c search HF · s suggested · r arena ·
//!   v control room · m multi-model · g agents · h remote hosts · l logs · n news · i installs;
//! - the control room: enter a server's dashboard · l / u load / unload a router's model · r
//!   restart · s stop · S stop all · a start another model (the planner) · k keep running on quit
//!   · c copy the URL · t try · e edit · p pin · i idle minutes · g GPUs · h history · ! alerts;
//! - [ ] on a server's dashboard (single or router): the previous / next running server's
//!   dashboard in its place, nothing stops; in the control room: the previous / next server;
//! - ↑↓ move the selection of a list; in a view with no list (a server's log, a log file) they
//!   scroll the text. PgUp/PgDn/Home/End and the wheel over a log always scroll the log.

pub mod agent;
pub mod arena;
pub mod bench;
pub mod config;
pub mod control;
pub mod dashboard;
pub mod disk;
pub mod hf;
pub mod hosts;
pub mod installs;
pub mod logs;
pub mod menu;
pub mod models;
pub mod news;
pub mod router;
pub mod splash;
#[cfg(test)]
pub mod tests;
pub mod tune;
pub mod view;
pub mod widgets;

use std::io::{self, stdout};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton,
    MouseEvent, MouseEventKind,
};
use ratatui::crossterm::{cursor, execute, terminal};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Padding, Paragraph, Wrap};
use ratatui::{Frame, Terminal};

use crate::common::*;
use crate::installs::{self as inst, Device, Install};
use crate::server::Server;
use widgets::*;

pub static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// A desktop notification, for what ends while the user may be looking elsewhere (a download, a
/// build, a crash). On a local Linux desktop notify-send; else the terminal's own notification,
/// which also travels over ssh: OSC 9 for iTerm2, OSC 777 for the others that have one (foot,
/// WezTerm, Ghostty, GNOME's). A terminal that knows neither ignores it.
pub(crate) fn notify(msg: &str) {
    if cfg!(test) {
        return; // not on the desktop of whoever runs the tests
    }
    let desktop = cfg!(target_os = "linux") && !over_ssh() && which("notify-send").is_some();
    if desktop {
        let mut c = Command::new("notify-send");
        c.args(["Corral", msg]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if let Ok(mut child) = c.spawn() {
            thread::spawn(move || child.wait()); // reap it
            return;
        }
    }
    // control characters would end the sequence early (or start another one); ; splits OSC 777
    let text: String = msg.chars().map(|c| if c.is_control() || c == ';' { ' ' } else { c }).collect();
    let iterm = std::env::var("TERM_PROGRAM").is_ok_and(|t| t == "iTerm.app");
    let sequence = if iterm { format!("\x1b]9;{text}\x07") } else { format!("\x1b]777;notify;Corral;{text}\x07") };
    let mut out = stdout();
    let _ = io::Write::write_all(&mut out, sequence.as_bytes());
    let _ = io::Write::flush(&mut out);
}

/// What a screen receives.
#[derive(Debug)]
pub enum Ev {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Answer(&'static str, Answer),
}

/// How a modal was closed.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Yes,
    No,
    Text(String),
    Pick(usize),
    Cancel,
}

/// What a screen wants the loop to do next.
pub enum Act {
    None,
    /// not handled: apply the defaults (back on Esc/q/right click)
    Pass,
    Push(Box<dyn Screen>),
    Pop,
    Replace(Box<dyn Screen>),
    /// back to the main menu
    Home,
}

/// Footer shortcut: (key it sends, label, description).
pub type Key = (KeyCode, &'static str, &'static str);

pub trait Screen {
    fn title(&self) -> String;
    fn keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![]
    }
    /// Keys the footer leaves out, for the ? window (which lists `keys` too).
    fn more_keys(&self, _ctx: &Ctx) -> Vec<Key> {
        vec![]
    }
    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx);
    fn on(&mut self, ev: &Ev, ctx: &mut Ctx) -> Act;
    fn tick(&mut self, _ctx: &mut Ctx) -> Act {
        Act::None
    }
    fn resume(&mut self, _ctx: &mut Ctx) {}
    /// false = draws the whole screen itself (no Corral header); the footer stays.
    fn chrome(&self) -> bool {
        true
    }
}

// -- background work ---------------------------------------------------------------------

/// Task threads running now: while there are some, frames come often (their messages show soon).
static TASKS: AtomicUsize = AtomicUsize::new(0);

struct Running;

impl Drop for Running {
    fn drop(&mut self) {
        TASKS.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn tasks_running() -> bool {
    TASKS.load(Ordering::Relaxed) > 0
}

/// A thread sending messages to the UI; `poll()` drains them without blocking.
pub struct Task<M> {
    rx: Receiver<M>,
    pub done: bool,
}

impl<M: Send + 'static> Task<M> {
    pub fn spawn(f: impl FnOnce(Sender<M>) + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        TASKS.fetch_add(1, Ordering::Relaxed);
        thread::spawn(move || {
            let _running = Running; // counted down even if `f` panics
            f(tx)
        });
        Self { rx, done: false }
    }

    /// Wrap a channel whose sender lives in some other task.
    pub fn from_rx(rx: Receiver<M>) -> Self {
        Self { rx, done: false }
    }

    /// One result, e.g. `Task::once(move || hub::search(&q))`.
    pub fn once(f: impl FnOnce() -> M + Send + 'static) -> Self {
        Self::spawn(move |tx| {
            let _ = tx.send(f());
        })
    }

    pub fn poll(&mut self) -> Vec<M> {
        let mut out = vec![];
        loop {
            match self.rx.try_recv() {
                Ok(m) => out.push(m),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.done = true;
                    break;
                }
            }
        }
        out
    }
}

/// The answer of a one-shot task once it's there; the task is then over (None again).
pub fn answer<T: Send + 'static>(task: &mut Option<Task<T>>) -> Option<T> {
    let t = task.as_mut()?;
    let out = t.poll().pop();
    if out.is_some() || t.done {
        *task = None;
    }
    out
}

/// Messages of a download task: next file, progress, end.
pub enum Fetch<T> {
    File(String),
    Prog(Dl),
    Done(Result<T, String>),
}

// -- shared context ------------------------------------------------------------------------

/// Host facts gathered at startup (and again after the active install changes).
#[derive(Default)]
pub struct Hw {
    pub step: usize, // how many of HW_STEPS are done
    pub inst: Option<Install>,
    pub ram: u64,
    pub version: String,
    pub devs: Vec<Device>,
}

pub const HW_STEPS: [crate::lang::Text; 4] = [
    ["active install", "installazione attiva"],
    ["available RAM", "RAM disponibile"],
    ["llama.cpp version", "versione llama.cpp"],
    ["GPU · --list-devices", "GPU · --list-devices"],
];

impl Hw {
    pub fn ready(&self) -> bool {
        self.step >= HW_STEPS.len()
    }
    /// Free VRAM of the largest GPU, in bytes.
    pub fn budget(&self) -> u64 {
        self.devs.iter().map(|x| x.free).max().unwrap_or(0) << 20
    }
}

enum HwMsg {
    Inst(Option<Install>),
    Ram(u64),
    Version(String),
    Devs(Vec<Device>),
}

fn hw_task(state: &State) -> Task<HwMsg> {
    let want = state.install.clone();
    Task::spawn(move |tx| {
        let inst = inst::active(&State { install: want, ..State::default() });
        let _ = tx.send(HwMsg::Inst(inst.clone()));
        let _ = tx.send(HwMsg::Ram(ram_available()));
        let _ = tx.send(HwMsg::Version(inst.as_ref().map_or("—".into(), inst::version)));
        let _ = tx.send(HwMsg::Devs(inst.as_ref().map_or(vec![], inst::devices)));
        // llama-server --help (up to 20 s on a cold cache): read here, not when a screen needs it
        if let Some(i) = &inst {
            crate::preset::supported_flags(&inst::server(i));
        }
    })
}

/// The port a restart keeps: the one the server `had`, when it had moved off its preset's port
/// `want` (taken at its start and still taken) and is free again. Otherwise the restart would take
/// the first free port from `want`, maybe a lower one, and the programs using it would lose it.
fn kept_port(host: &str, want: &str, had: Option<u16>) -> Option<u16> {
    let (want, had) = (want.parse::<u16>().ok()?, had?);
    if had <= want || had > want.saturating_add(200) {
        return None;
    }
    let taken: Vec<u16> =
        crate::server::running_now().iter().filter_map(|r| r.base.rsplit(':').next()?.parse().ok()).collect();
    let free = |p| crate::server::pick_port(host, p, &taken) == Some(p);
    (!free(want) && free(had)).then_some(had)
}

/// What a restart starts again (see `Ctx::restart`).
#[derive(Clone)]
enum Relaunch {
    /// the model with the preset it ran ("" = not recorded: the selected one)
    Model(PathBuf, String),
    Profile(String),
}

struct Toast {
    msg: String,
    color: u32,
    until: Instant,
}

/// Everything screens share: saved state, host facts, the open modal, toasts, the pointer.
pub struct Ctx {
    pub state: State,
    pub hw: Hw,
    mouse: Option<Position>,
    modal: Option<(&'static str, Modal)>,
    toasts: Vec<Toast>,
    hw_task: Option<Task<HwMsg>>,
    devs_task: Option<Task<(Vec<Device>, u64)>>,
    /// detect the hardware when asked (false in tests: their facts are made up)
    detect: bool,
    /// the servers left running by an earlier Corral, being looked for
    adopting: Option<Task<Vec<Server>>>,
    /// when to look in run/ again for servers started meanwhile (the CLI, a service); None = never
    rescan: Option<Instant>,
    /// servers stopped to start again (see `restart`)
    relaunch: Vec<(u64, Relaunch)>,
    /// llama-server processes (dropping one stops it, unless it's kept running after exit)
    pub servers: Vec<Server>,
    /// a program to give the terminal to, until it ends (a host's Corral over ssh -t)
    pub foreground: Option<Command>,
    /// the last alert shown as a toast (`fleet::alerts`)
    alert_seq: u64,
    /// the servers (id, pid) the routers' rules were handed to: a new one gets them too
    ruled: Vec<(u64, u32)>,
    /// (server id, model id) whose slots the screen on top wants read, said again at every tick
    watch_wanted: Option<(u64, String)>,
    /// (server id, its pid, model id) the routers were told to read the slots of
    watching: Option<(u64, u32, String)>,
    /// (alias, host) of the servers whose crash `restart_crashed` told in this turn
    crash_told: Vec<(String, String)>,
}

impl Ctx {
    pub fn new(state: State) -> Self {
        let mut c = Self::bare(state);
        c.detect = true;
        c.reload_hw();
        // each run file may cost a /health timeout: not before the first frame
        c.rescan = Some(Instant::now() + RESCAN);
        c.adopting = Some(Task::spawn(|tx| {
            if let Err(unread) = tx.send(crate::server::adopt()) {
                // Corral quit meanwhile: dropping them would stop servers it never showed
                std::mem::forget(unread.0);
            }
        }));
        c
    }

    /// No background detection (tests).
    pub fn bare(state: State) -> Self {
        Self {
            state,
            hw: Hw::default(),
            mouse: None,
            modal: None,
            toasts: vec![],
            hw_task: None,
            devs_task: None,
            detect: false,
            adopting: None,
            rescan: None,
            relaunch: vec![],
            servers: vec![],
            foreground: None,
            // what was noticed before this Corral's screens existed isn't news
            alert_seq: crate::fleet::alerts::since(0).last().map_or(0, |a| a.seq),
            ruled: vec![],
            watch_wanted: None,
            watching: None,
            crash_told: vec![],
        }
    }

    /// The adoption of the servers an earlier Corral left running is still under way.
    pub fn adopting(&self) -> bool {
        self.adopting.is_some()
    }

    /// The servers of this computer running now, but `but` (a server's id).
    pub fn others_running(&self, but: Option<u64>) -> usize {
        self.servers.iter().filter(|s| s.running() && s.host().is_none() && Some(s.id) != but).count()
    }

    /// The screen on top wants router server `id` to read the slots of `model` (None: of none).
    /// Call it at every `tick`: what no screen on top asks for stops (see `apply_watch`).
    pub fn watch(&mut self, want: Option<(u64, String)>) {
        self.watch_wanted = want;
    }

    /// Tell the routers what the screen on top asked for in its tick (and forget the ask).
    fn apply_watch(&mut self) {
        let want = self.watch_wanted.take();
        let pid_of = |c: &Ctx, id: u64| c.servers.iter().find(|s| s.id == id).map(|s| s.pid);
        let now = want.as_ref().and_then(|(id, m)| Some((*id, pid_of(self, *id)?, m.clone())));
        if now == self.watching {
            return;
        }
        if let Some((id, pid, _)) = self.watching.take()
            && let Some(s) = self.servers.iter().find(|s| s.id == id && s.pid == pid)
        {
            s.watch_model(None);
        }
        if let Some((id, pid, model)) = &now
            && let Some(s) = self.servers.iter().find(|s| s.id == *id && s.pid == *pid)
        {
            s.watch_model(Some(model.clone()));
        }
        self.watching = now;
    }

    pub fn set_mouse(&mut self, p: Option<Position>) {
        self.mouse = p;
    }

    pub fn ask(&mut self, tag: &'static str, m: Modal) {
        self.modal = Some((tag, m));
    }

    pub fn toast(&mut self, msg: impl Into<String>, color: u32) {
        let until = Instant::now() + Duration::from_secs(if color == ERR { 8 } else { 4 });
        self.toasts.push(Toast { msg: msg.into(), color, until });
    }

    pub fn error(&mut self, msg: impl Into<String>) {
        self.toast(format!("✖ {}", msg.into()), ERR);
    }

    pub fn save(&mut self) {
        if let Err(e) = save_state(&self.state) {
            self.error(e);
        }
    }

    /// A server that crashed comes back by itself, a few times (see `Server::restart`).
    fn restart_crashed(&mut self) {
        use crate::server::{RESTART_WINDOW, RESTARTS, Restart, last_error};
        for i in 0..self.servers.len() {
            let Some(restart) = self.servers[i].restart() else { continue };
            let s = &self.servers[i];
            self.crash_told.push((s.dash.alias().to_string(), s.host().unwrap_or("").to_string()));
            let code = s.dash.exit_code.unwrap_or(-1);
            let what = trf!("{} stopped (code {code})", "{} si è fermato (codice {code})", s.dash.alias());
            let error = last_error(s.log_path());
            let why = if error.is_empty() { String::new() } else { format!(" · {error}") };
            match restart {
                Restart::Started(fresh) => {
                    self.toast(trf!("⚠ {what}: restarting it{why}", "⚠ {what}: lo riavvio{why}"), WARN);
                    notify(&trf!("{what}: restarting it", "{what}: lo riavvio"));
                    self.servers[i] = *fresh;
                }
                Restart::GaveUp => {
                    let minutes = RESTART_WINDOW.as_secs() / 60;
                    self.error(trf!(
                        "{what} {RESTARTS} times in {minutes} minutes: it stays down{why}",
                        "{what} {RESTARTS} volte in {minutes} minuti: resta fermo{why}"
                    ));
                    notify(&trf!(
                        "{what} {RESTARTS} times in {minutes} minutes: it stays down",
                        "{what} {RESTARTS} volte in {minutes} minuti: resta fermo"
                    ));
                }
                Restart::Failed(e) => {
                    self.error(trf!("{what} and won't start again: {e}", "{what} e non riparte: {e}"));
                    notify(&trf!("{what} and won't start again", "{what} e non riparte"));
                }
            }
        }
    }

    /// A server adopted, started or restarted (a new pid): every router gets its profile's rules,
    /// so pins and idle unloads work without the control room open.
    fn hand_rules(&mut self) {
        let now: Vec<(u64, u32)> = self.servers.iter().map(|s| (s.id, s.pid)).collect();
        if now != self.ruled {
            crate::fleet::apply_rules(&mut self.servers, &self.state);
            self.ruled = now;
        }
    }

    /// Each new alert about one of these servers as a toast, in its tone. A crash of a server
    /// started here is told by `restart_crashed` already (one adopted from run/ isn't: told here).
    fn show_alerts(&mut self) {
        use crate::fleet::alerts::{self, Kind};
        let crash_told = std::mem::take(&mut self.crash_told);
        let new = alerts::since(self.alert_seq);
        let Some(last) = new.last() else { return };
        self.alert_seq = last.seq;
        for a in new {
            let ours = self.servers.iter().any(|s| s.dash.alias() == a.server && s.host().unwrap_or("") == a.host);
            let told = a.model.is_empty()
                && matches!(a.kind, Kind::Crashed { .. } | Kind::GaveUp { .. })
                && crash_told.iter().any(|(alias, host)| *alias == a.server && *host == a.host);
            if !ours || told {
                continue;
            }
            let tone = a.tone();
            let mark = match tone {
                crate::dashboard::Tone::Bad => "✖ ",
                crate::dashboard::Tone::Warning => "⚠ ",
                _ => "",
            };
            if tone == crate::dashboard::Tone::Bad {
                notify(&a.text());
            }
            self.toast(format!("{mark}{}", a.text()), dashboard::tone_color(tone));
        }
    }

    /// Re-detect install/version/GPUs in the background (values stay until replaced).
    pub fn reload_hw(&mut self) {
        self.hw.step = 0;
        self.hw_task = Some(hw_task(&self.state));
    }

    /// Free VRAM and RAM change while servers run: read them again in the background (the
    /// screens that size models call it when they open). No-op without detection (tests).
    /// No detection of the hardware under way: `hw` is as fresh as it gets.
    pub fn devices_known(&self) -> bool {
        self.hw_task.is_none() && self.devs_task.is_none()
    }

    pub fn refresh_devices(&mut self) {
        if !self.detect || self.hw_task.is_some() || self.devs_task.is_some() {
            return;
        }
        let Some(i) = self.hw.inst.clone() else { return };
        self.devs_task = Some(Task::once(move || (inst::devices(&i), ram_available())));
    }

    /// Stop server `id` and start it again with the preset it ran (or its profile) as saved now: what applies
    /// a change. The new process takes the same id, so the screens showing it follow it.
    pub fn restart(&mut self, id: u64) -> Result<(), String> {
        let Some(s) = self.servers.iter_mut().find(|s| s.id == id) else { return Ok(()) };
        if s.host().is_some() {
            return Err(tr!(
                "it runs on another computer: restart it there",
                "gira su un altro computer: riavvialo lì"
            )
            .into());
        }
        if s.uses_rpc() {
            return Err(tr!(
                "it uses other hosts' GPUs: stop it, then start it from its preset",
                "usa GPU di altri host: fermalo, poi avvialo dal suo preset"
            )
            .into());
        }
        let what = if s.dash.is_router() {
            Relaunch::Profile(s.dash.alias().to_string())
        } else {
            Relaunch::Model(PathBuf::from(&s.dash.info.model), s.preset().to_string())
        };
        let alias = s.dash.alias().to_string();
        if s.running() {
            s.stop();
        }
        self.relaunch.retain(|(r, _)| *r != id);
        self.relaunch.push((id, what));
        self.toast(trf!("restarting {alias}…", "riavvio {alias}…"), OK);
        Ok(())
    }

    /// The restarts whose old process has ended: start them.
    fn relaunch_ready(&mut self) {
        let up = |c: &Ctx, id: u64| c.servers.iter().any(|s| s.id == id && s.running());
        let (ready, waiting): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.relaunch).into_iter().partition(|(id, _)| !up(self, *id));
        self.relaunch = waiting;
        for (id, what) in ready {
            if let Err(e) = self.relaunch_one(id, &what) {
                self.error(trf!("can't restart it: {e}", "impossibile riavviarlo: {e}"));
            }
        }
    }

    fn relaunch_one(&mut self, id: u64, what: &Relaunch) -> Result<(), String> {
        let inst = self
            .hw
            .inst
            .clone()
            .ok_or(tr!("no active llama.cpp install", "nessuna installazione di llama.cpp attiva"))?;
        // the port it had: kept when it had moved off its preset's port (see `kept_port`)
        let had = self
            .servers
            .iter()
            .find(|s| s.id == id)
            .and_then(|s| s.dash.info.endpoint.rsplit(':').next()?.parse().ok());
        let launch = match what {
            Relaunch::Model(m, recorded) => {
                // the preset it ran, as saved now (the selected one if that's gone or wasn't recorded)
                let names = crate::preset::preset_names(&self.state, m);
                let name = match names.contains(recorded) {
                    true => recorded.clone(),
                    false => crate::preset::preset_name(&self.state, m),
                };
                let mut p = crate::preset::get_named(&self.state, m, &name);
                if let Some(port) = kept_port(&p["host"], &p["port"], had) {
                    p.insert("port".into(), port.to_string());
                }
                if !crate::preset::rpc_hosts(&p).is_empty() {
                    return Err(tr!(
                        "the preset now uses other hosts' GPUs: start it from the preset",
                        "ora il preset usa GPU di altri host: avvialo dal preset"
                    )
                    .into());
                }
                let mut launch = crate::server::model_launch(&inst, &self.hw.version, m, &p);
                crate::server::name_preset(&mut launch, &name);
                launch
            }
            Relaunch::Profile(name) => {
                let mut state = self.state.clone();
                if let Some(prof) = state.routers.get_mut(name) {
                    let o = crate::router::opts(prof);
                    if let Some(port) = kept_port(&o["host"], &o["port"], had) {
                        prof.opts.insert("port".into(), port.to_string());
                    }
                }
                crate::server::profile_launch(&state, &inst, &self.hw.version, name)?
            }
        };
        for note in &launch.notes {
            self.toast(format!("⚠ {note}"), WARN);
        }
        let mut fresh = Server::start(&launch, vec![])?;
        fresh.id = id;
        match self.servers.iter().position(|s| s.id == id) {
            Some(i) => {
                if self.servers[i].keep {
                    fresh.set_keep(true);
                }
                self.servers[i] = fresh;
            }
            None => self.servers.push(fresh),
        }
        Ok(())
    }

    pub fn hovered(&self, r: Rect) -> bool {
        self.mouse.is_some_and(|p| r.contains(p))
    }

    fn pump(&mut self) {
        if let Some(found) = answer(&mut self.adopting)
            && !found.is_empty()
        {
            let n = found.len();
            let msg = trf!(
                "{n} servers still running, picked up again: menu › control room",
                "{n} server ancora attivi ripresi: menu › sala controllo"
            );
            self.toast(msg, OK);
            self.servers.extend(found);
        }
        if self.adopting.is_none() && self.rescan.is_some_and(|t| t <= Instant::now()) {
            self.rescan = Some(Instant::now() + RESCAN);
            let found = crate::server::adopt_new(&self.servers); // reads run/ only: quick
            for s in &found {
                let msg = trf!(
                    "{} started outside Corral: menu › control room",
                    "{} avviato fuori da Corral: menu › sala controllo",
                    s.dash.alias()
                );
                self.toast(msg, OK);
            }
            self.servers.extend(found);
        }
        for s in &mut self.servers {
            s.pump();
        }
        self.restart_crashed();
        self.relaunch_ready();
        self.hand_rules();
        self.show_alerts();
        if let Some((devs, ram)) = answer(&mut self.devs_task) {
            (self.hw.devs, self.hw.ram) = (devs, ram);
        }
        self.toasts.retain(|t| t.until > Instant::now());
        let Some(t) = self.hw_task.as_mut() else { return };
        for m in t.poll() {
            match m {
                HwMsg::Inst(i) => self.hw.inst = i,
                HwMsg::Ram(r) => self.hw.ram = r,
                HwMsg::Version(v) => self.hw.version = v,
                HwMsg::Devs(d) => self.hw.devs = d,
            }
            self.hw.step += 1;
        }
        if t.done {
            self.hw_task = None;
        }
    }
}

// -- terminal --------------------------------------------------------------------------------

fn enter() -> io::Result<Terminal<CrosstermBackend<io::Stdout>>> {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        leave();
        hook(info);
    }));
    take_screen()?;
    Terminal::new(CrosstermBackend::new(stdout()))
}

/// Raw keys, the alternate screen, the mouse: the terminal as the UI wants it.
fn take_screen() -> io::Result<()> {
    terminal::enable_raw_mode()?;
    execute!(stdout(), terminal::EnterAlternateScreen, EnableMouseCapture)
}

/// Give the terminal back (idempotent: also called from the panic hook).
pub fn leave() {
    let _ = execute!(stdout(), DisableMouseCapture, terminal::LeaveAlternateScreen, cursor::Show);
    let _ = terminal::disable_raw_mode();
}

/// Run the UI until the last screen closes. `problem`: why the saved state couldn't be read
/// (shown as an error); `yes` = start the last model right away.
pub fn run(state: State, problem: Option<String>, yes: bool) -> io::Result<()> {
    LazyLock::force(&START);
    let mut term = enter()?;
    // SIGTERM/SIGHUP/console close: the quit thread stops the servers (their own guards), then this
    let _quit = on_quit(leave);
    let mut app = App::new(vec![Box::new(menu::Menu::new()), Box::new(splash::Splash::new(yes))], Ctx::new(state));
    if let Some(p) = problem {
        app.ctx.error(p);
    }
    let res = app.run(&mut term);
    if quit_requested() {
        // the quit thread (common::on_quit) stops the servers, restores the terminal and exits; dropping
        // the screens here would race it, and their second SIGINT would turn the stop into a kill
        loop {
            thread::park();
        }
    }
    // the servers that stop with Corral, before the terminal goes back to the shell: all at once,
    // each one's graceful stop can take seconds
    let stopping = app.ctx.servers.iter().filter(|s| s.stops_on_quit()).count();
    if stopping > 0 {
        let msg = if stopping == 1 {
            tr!("stopping 1 server…", "fermo 1 server…").to_string()
        } else {
            trf!("stopping {stopping} servers…", "fermo {stopping} server…")
        };
        let _ = term.draw(|f| {
            let area = f.area();
            f.render_widget(Block::new().style(bg(BG)), area);
            let r = Rect { y: area.height / 2, height: 1, ..area };
            f.render_widget(Paragraph::new(sp(msg, bold(WARN))).centered(), r);
        });
    }
    stop_servers(std::mem::take(&mut app.ctx.servers));
    drop(app);
    leave();
    res
}

/// Drop `servers` all at once: each one that `stops_on_quit` stops (waiting up to a few seconds
/// for its graceful end), side by side instead of one after the other.
pub(crate) fn stop_servers(servers: Vec<Server>) {
    thread::scope(|scope| {
        for s in servers {
            scope.spawn(move || drop(s));
        }
    });
}

/// The dialogs the loop asks itself (their answers don't reach the screens).
const QUIT: &str = "corral-quit";
const HELP: &str = "corral-help";

/// How long to wait for an event before the next frame: short while something moves on screen
/// or a task works in the background (its messages show soon), longer when all is still. A key or
/// a click always draws at once.
/// How often run/ is read for servers started outside this Corral.
const RESCAN: Duration = Duration::from_secs(3);

pub(crate) fn frame_wait(animated: bool, busy: bool) -> Duration {
    Duration::from_millis(if animated || busy { 80 } else { 300 })
}

struct App {
    stack: Vec<Box<dyn Screen>>,
    ctx: Ctx,
    footer: Zones<KeyCode>,
    servers_zone: Rect, // the header's running servers counter (a click opens the control room)
}

impl App {
    fn new(stack: Vec<Box<dyn Screen>>, ctx: Ctx) -> Self {
        Self { stack, ctx, footer: Zones::default(), servers_zone: Rect::default() }
    }

    fn run(&mut self, term: &mut Terminal<CrosstermBackend<io::Stdout>>) -> io::Result<()> {
        // a quit signal ends the loop (when it isn't stuck: see common::on_quit); `run` takes it from there
        while !self.stack.is_empty() && !quit_requested() {
            self.turn();
            if self.stack.is_empty() || quit_requested() {
                break;
            }
            term.draw(|f| self.draw(f))?;
            if event::poll(frame_wait(animated(), tasks_running()))? {
                // drain the burst (mouse motion, paste) before the next frame
                while self.stack.last().is_some() {
                    let e = event::read()?;
                    self.event(e);
                    if !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
            if let Some(cmd) = self.ctx.foreground.take() {
                self.hand_over(term, cmd)?;
            }
        }
        Ok(())
    }

    /// One turn of the loop before a frame: background messages, the top screen's tick, what it
    /// wants the routers to watch.
    fn turn(&mut self) {
        self.ctx.pump();
        if let Some(top) = self.stack.last_mut() {
            let a = top.tick(&mut self.ctx);
            self.apply(a);
        }
        self.ctx.apply_watch();
    }

    /// Give the terminal to `cmd` until it ends (the screen of the shell comes back meanwhile),
    /// then take it back. A failure stays on screen until Enter: ssh says why there.
    fn hand_over(&mut self, term: &mut Terminal<CrosstermBackend<io::Stdout>>, mut cmd: Command) -> io::Result<()> {
        leave();
        let status = without_interrupt(|| cmd.status());
        let ok = status.as_ref().is_ok_and(|s| s.success());
        if let Err(e) = &status {
            println!("{}", trf!("can't start ssh: {e}", "impossibile avviare ssh: {e}"));
        }
        if !ok {
            println!("\n{}", tr!("(enter to go back to Corral)", "(invio per tornare a Corral)"));
            let _ = io::stdin().read_line(&mut String::new());
        }
        take_screen()?;
        term.clear()?;
        if let Some(top) = self.stack.last_mut() {
            top.resume(&mut self.ctx);
        }
        Ok(())
    }

    fn event(&mut self, e: Event) {
        match e {
            // Windows reports releases too
            Event::Key(k) if k.kind != KeyEventKind::Release => self.dispatch(Ev::Key(k)),
            Event::Mouse(m) => {
                let p = Position::new(m.column, m.row);
                match m.kind {
                    MouseEventKind::Moved | MouseEventKind::Drag(_) => self.ctx.set_mouse(Some(p)),
                    MouseEventKind::Down(MouseButton::Left) if self.ctx.modal.is_none() => match self.footer.at(p) {
                        Some(code) => self.dispatch(Ev::Key(KeyEvent::new(code, KeyModifiers::NONE))),
                        None if self.servers_zone.contains(p) => self.open_servers(),
                        None => self.dispatch(Ev::Mouse(m)),
                    },
                    _ => self.dispatch(Ev::Mouse(m)),
                }
            }
            _ => {} // resize: the next frame redraws at the new size
        }
    }

    fn dispatch(&mut self, ev: Ev) {
        if let Some((tag, m)) = self.ctx.modal.as_mut() {
            if is_ctrl_c(&ev) {
                self.ctx.modal = None; // Ctrl+C always gets out of a modal
                return;
            }
            if let Some(ans) = m.on(&ev) {
                let tag = *tag;
                self.ctx.modal = None;
                self.dispatch(Ev::Answer(tag, ans));
            }
            return;
        }
        match &ev {
            Ev::Answer(QUIT, a) => return self.answer_quit(a),
            Ev::Answer(HELP, _) => return,
            Ev::Key(k) if k.code == KeyCode::F(1) => return self.help(),
            _ => {}
        }
        let Some(top) = self.stack.last_mut() else { return };
        match top.on(&ev, &mut self.ctx) {
            Act::Pass => {
                // back: q, Esc, right click; at the main menu only q (and Ctrl+C) quit
                let root = self.stack.len() == 1;
                let back = match &ev {
                    Ev::Key(k) => k.code == KeyCode::Char('q') || (k.code == KeyCode::Esc && !root),
                    Ev::Mouse(m) => m.kind == MouseEventKind::Down(MouseButton::Right) && !root,
                    Ev::Answer(..) => false,
                };
                if is_ctrl_c(&ev) {
                    self.quit(); // everything closes (first the question, when servers would stop)
                } else if key(&ev) == Some(KeyCode::Char('?')) {
                    self.help();
                } else if back {
                    self.apply(Act::Pop);
                }
            }
            a => self.apply(a),
        }
    }

    /// Close every screen; first ask when that would stop servers running here.
    fn quit(&mut self) {
        let stopping: Vec<&Server> = self.ctx.servers.iter().filter(|s| s.stops_on_quit()).collect();
        if stopping.is_empty() {
            self.stack.clear();
            return;
        }
        let m = quit_question(&stopping);
        self.ctx.ask(QUIT, m);
    }

    fn answer_quit(&mut self, a: &Answer) {
        match a {
            Answer::Pick(0) => self.stack.clear(), // dropped with the app, they stop
            Answer::Pick(1) => {
                for s in self.ctx.servers.iter_mut().filter(|s| s.stops_on_quit()) {
                    s.set_keep(true); // the next Corral adopts them
                }
                self.stack.clear();
            }
            _ => {}
        }
    }

    /// The ? window: the keys of the screen on top.
    fn help(&mut self) {
        let Some(top) = self.stack.last() else { return };
        let mut keys = top.keys(&self.ctx);
        keys.extend(top.more_keys(&self.ctx));
        let m = help_window(&top.title(), &keys);
        self.ctx.ask(HELP, m);
    }

    /// The control room, unless it's already on top.
    fn open_servers(&mut self) {
        let title = tr!("control room", "sala controllo");
        if self.stack.last().is_some_and(|s| s.title() != title) {
            self.apply(Act::Push(Box::new(dashboard::Servers::new())));
        }
    }

    fn apply(&mut self, a: Act) {
        let resumed = match a {
            Act::None | Act::Pass => false,
            Act::Push(s) => {
                self.stack.push(s);
                false
            }
            Act::Pop if self.stack.len() == 1 => {
                self.quit(); // the last screen: the same as quitting
                false
            }
            Act::Pop => {
                self.stack.pop();
                true
            }
            Act::Replace(s) => {
                self.stack.pop();
                self.stack.push(s);
                false
            }
            Act::Home => {
                self.stack.truncate(1);
                true
            }
        };
        if resumed && let Some(top) = self.stack.last_mut() {
            top.resume(&mut self.ctx);
        }
    }

    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        f.render_widget(Block::new().style(bg(BG)), area);
        let Some(top) = self.stack.last_mut() else { return };
        let mut keys = top.keys(&self.ctx);
        if top.chrome() {
            keys.push(help_key(&keys));
        }
        // one row of shortcuts, or two when they don't fit in one
        let foot_rows = footer_rows(&keys, area.width).len().max(1) as u16;
        let [main, foot] = Layout::vertical([Constraint::Fill(1), Constraint::Length(foot_rows)]).areas(area);
        if top.chrome() {
            let [head, body] = Layout::vertical([Constraint::Length(2), Constraint::Fill(1)]).areas(main);
            let crumbs: Vec<String> = self.stack.iter().map(|s| s.title()).collect();
            self.servers_zone = draw_header(f, head, &crumbs, &self.ctx);
            let body = Rect { x: body.x + 1, width: body.width.saturating_sub(2), ..body };
            if let Some(top) = self.stack.last_mut() {
                top.draw(f, body, &self.ctx);
            }
        } else {
            top.draw(f, main, &self.ctx);
        }
        self.footer = draw_footer(f, foot, &keys, &self.ctx);
        if let Some((tag, mut m)) = self.ctx.modal.take() {
            m.draw(f, main, &self.ctx);
            self.ctx.modal = Some((tag, m));
        }
        draw_toasts(f, main, &self.ctx);
        scrub(f.buffer_mut());
    }
}

/// Blank out control characters before the frame reaches the terminal. Text from outside (a feed's
/// title, a GGUF's metadata echoed in a server's log, a model's answer, another host's JSON) can
/// carry an ESC, and ratatui's Paragraph puts it in the cells as it is: the terminal would run the
/// sequence (write the clipboard, clear the screen, rename the window). One pass here covers every
/// screen, the ones to come too.
fn scrub(buf: &mut ratatui::buffer::Buffer) {
    for cell in buf.content.iter_mut() {
        if cell.symbol().contains(char::is_control) {
            cell.set_symbol(" ");
        }
    }
}

/// "N servers are running here": stop them, keep them running, or stay.
fn quit_question(stopping: &[&Server]) -> Modal {
    let n = stopping.len();
    let title = if n == 1 {
        tr!("1 server is running here", "1 server è attivo qui").to_string()
    } else {
        trf!("{n} servers are running here", "{n} server sono attivi qui")
    };
    let mut body: Vec<Line<'static>> = stopping
        .iter()
        .take(6)
        .map(|s| {
            Line::from(vec![
                sp("● ", st(OK)),
                sp(s.dash.alias().to_string(), bold(FG)),
                sp(format!("  {}", s.dash.endpoint()), st(DIM)),
            ])
        })
        .collect();
    if n > 6 {
        body.push(Line::from(sp(trf!("… and {} more", "… e altri {}", n - 6), st(DIM))));
    }
    let lent = stopping.iter().filter(|s| s.uses_rpc()).count();
    if lent > 0 {
        body.push(Line::from(sp(
            trf!(
                "{lent} of them use other hosts' GPUs: they stop in any case",
                "{lent} usano GPU di altri host: si fermano comunque"
            ),
            st(WARN),
        )));
    }
    body.push(Line::default());
    let (stop, keep, next) = if n == 1 {
        (
            tr!("stop it and quit", "fermalo ed esci"),
            tr!("keep it running and quit", "lascialo attivo ed esci"),
            tr!("the next Corral picks it up", "il prossimo Corral lo riprende"),
        )
    } else {
        (
            tr!("stop them and quit", "fermali ed esci"),
            tr!("keep them running and quit", "lasciali attivi ed esci"),
            tr!("the next Corral picks them up", "il prossimo Corral li riprende"),
        )
    };
    let rows = vec![
        vec![cell(stop), sp(tr!("the models unload", "i modelli si scaricano"), st(DIM))],
        vec![cell(keep), sp(next, st(DIM))],
        vec![cell(tr!("cancel", "annulla")), sp(tr!("stay in Corral", "resta in Corral"), st(DIM))],
    ];
    Modal::choose(&title, &[tr!("on quitting", "all'uscita"), ""], rows, 1).with_body(body).with_color(WARN)
}

/// The footer's button for the ? window: F1 where the screen uses ? itself.
fn help_key(keys: &[Key]) -> Key {
    let taken = keys.iter().any(|k| k.0 == KeyCode::Char('?'));
    (KeyCode::F(1), if taken { "F1" } else { "?" }, tr!("keys", "tasti"))
}

/// The keys of screen `title`: its own, then the ones every screen has.
pub(crate) fn help_window(title: &str, keys: &[Key]) -> Modal {
    let mut all: Vec<Key> = vec![];
    for k in keys {
        if !all.iter().any(|a| a.1 == k.1) {
            all.push(*k);
        }
    }
    let common: [Key; 4] = [
        (KeyCode::Esc, "esc / q", tr!("back (right click too)", "indietro (anche clic destro)")),
        (KeyCode::F(1), "? / F1", tr!("these keys", "questi tasti")),
        (KeyCode::Null, "ctrl+c", tr!("quit Corral", "esci da Corral")),
        (
            KeyCode::Null,
            tr!("mouse", "mouse"),
            tr!("click, wheel; a click on the footer's keys", "clic, rotella; un clic sui tasti in basso"),
        ),
    ];
    let w = all.iter().chain(&common).map(|k| len(k.1)).max().unwrap_or(0);
    let line = |k: &Key| Line::from(vec![sp(format!("{:>w$}  ", k.1), bold(SIDE)), sp(k.2, st(FG))]);
    let mut body: Vec<Line<'static>> = all.iter().filter(|k| k.0 != KeyCode::Esc).map(line).collect();
    body.push(Line::default());
    body.extend(common.iter().map(line));
    Modal::info(&trf!("keys · {title}", "tasti · {title}"), CYAN, body)
}

// -- chrome ------------------------------------------------------------------------------------

/// The bar on top: the wordmark, where you are, and on the right the active llama.cpp and how many
/// servers are running. A blank row under it separates it from the screen.
fn draw_header(f: &mut Frame, area: Rect, crumbs: &[String], ctx: &Ctx) -> Rect {
    let bar_row = Rect { height: 1, ..area };
    f.render_widget(Block::new().style(bg(SURFACE)), bar_row);
    let mut spans = vec![sp(" ◆ CORRAL ", bold(BG).bg(rgb(SIDE))), sp("  ", st(FG))];
    for (i, c) in crumbs.iter().enumerate() {
        if i > 0 {
            spans.push(sp(" › ", st(FAINT)));
        }
        let last = i + 1 == crumbs.len();
        spans.push(sp(c.clone(), if last { bold(FG) } else { st(DIM) }));
    }
    let mut right: Vec<Span> = vec![];
    let running = ctx.servers.iter().filter(|s| s.running()).count();
    let mut counter = 0; // its width
    if running > 0 {
        let label = if running == 1 {
            tr!("1 server running", "1 server attivo").to_string()
        } else {
            trf!("{running} servers running", "{running} server attivi")
        };
        counter = len(&label) + 2;
        right.push(sp("● ", st(OK)));
        right.push(sp(label, st(FG)));
        right.push(sp("   ", st(FG)));
    }
    match &ctx.hw.inst {
        Some(i) => {
            right.push(sp("llama.cpp ", st(FAINT)));
            right.push(sp(i.name.clone(), st(DIM)));
        }
        None if ctx.hw.step == 0 => right.push(sp(tr!("detecting…", "rilevamento…"), st(FAINT))),
        None => right.push(sp(tr!("no install", "nessuna installazione"), st(WARN))),
    }
    right.push(sp(" ", st(FG)));
    let used: usize = spans.iter().map(|s| len(&s.content)).sum();
    let right_w: usize = right.iter().map(|s| len(&s.content)).sum();
    let gap = (area.width as usize).saturating_sub(used + right_w);
    let mut zone = Rect::default();
    if gap > 1 {
        spans.push(sp(" ".repeat(gap), st(FG)));
        spans.extend(right);
        zone = Rect::new(bar_row.x + (used + gap) as u16, bar_row.y, counter as u16, 1);
    }
    f.render_widget(Paragraph::new(Line::from(spans)).style(bg(SURFACE)), bar_row);
    zone
}

/// Columns of a shortcut button: " label " and " description".
fn button_width(label: &str, desc: &str) -> usize {
    len(label) + 2 + 1 + len(desc)
}

/// The buttons in rows of `width` columns, left to right, a new row when the next doesn't fit.
fn pack(keys: &[Key], width: u16) -> Vec<Vec<Key>> {
    let mut rows: Vec<Vec<Key>> = vec![vec![]];
    let mut x = 1; // the footer starts one column in
    for &key in keys {
        let w = button_width(key.1, key.2);
        let row_has_room = x + w <= width as usize;
        if !row_has_room && rows.last().is_some_and(|r| !r.is_empty()) {
            rows.push(vec![]);
            x = 1;
        }
        if let Some(row) = rows.last_mut() {
            row.push(key);
        }
        x += w + 3;
    }
    rows
}

/// The footer's rows for `width` columns, the first arrangement that shows every button: one row,
/// one row with each description cut to its first word, two rows, two rows cut. When even that
/// is too much, the buttons that don't fit are left out, but never Esc: it's the way out.
pub(crate) fn footer_rows(keys: &[Key], width: u16) -> Vec<Vec<Key>> {
    let short: Vec<Key> =
        keys.iter().map(|&(code, label, desc)| (code, label, desc.split(' ').next().unwrap_or(desc))).collect();
    let attempts = [(keys, 1), (short.as_slice(), 1), (keys, 2), (short.as_slice(), 2)];
    for (buttons, most_rows) in attempts {
        let rows = pack(buttons, width);
        if rows.len() <= most_rows {
            return rows;
        }
    }
    // the way out first, so it isn't one of the buttons left out
    let mut ordered: Vec<Key> = short.iter().filter(|k| k.0 == KeyCode::Esc).copied().collect();
    ordered.extend(short.iter().filter(|k| k.0 != KeyCode::Esc));
    let mut rows = pack(&ordered, width);
    rows.truncate(2);
    rows
}

/// Shortcut buttons, on the rows `footer_rows` gives (as many as `area` has); returns their click
/// zones.
pub(crate) fn draw_footer(f: &mut Frame, area: Rect, keys: &[Key], ctx: &Ctx) -> Zones<KeyCode> {
    let mut zones = Zones::default();
    f.render_widget(Block::new().style(bg(SURFACE)), area);
    for (i, row) in footer_rows(keys, area.width).iter().enumerate().take(area.height as usize) {
        let y = area.y + i as u16;
        let mut spans: Vec<Span> = vec![sp(" ", st(FG))];
        let mut x = area.x + 1;
        for &(code, label, desc) in row {
            let w = button_width(label, desc) as u16;
            let r = Rect::new(x, y, w.min(area.right().saturating_sub(x)), 1);
            let hot = ctx.hovered(r);
            let badge = if hot { bold(BG).bg(rgb(SIDE)) } else { bold(SIDE).bg(rgb(SEL)) };
            spans.push(sp(format!(" {label} "), badge));
            spans.push(sp(format!(" {desc}"), st(if hot { FG } else { DIM })));
            spans.push(sp("   ", st(FG)));
            zones.add(r, code);
            x += w + 3;
        }
        f.render_widget(Paragraph::new(Line::from(spans)), Rect { y, height: 1, ..area });
    }
    zones
}

/// Notices, newest at the bottom right: a raised strip with a stripe in the notice's colour.
pub(crate) fn draw_toasts(f: &mut Frame, area: Rect, ctx: &Ctx) {
    let mut y = area.bottom();
    for t in ctx.toasts.iter().rev() {
        // as wide as the message (at least 20 columns), but never wider than the screen
        let w = (len(&t.msg) as u16 + 5).max(20).min(area.width.saturating_sub(2));
        let text = vec![Line::from(sp(t.msg.clone(), st(FG)))];
        let h = wrapped(&text, w.saturating_sub(5)) + 2;
        let p = Paragraph::new(text).wrap(Wrap { trim: true });
        if y < area.y + h {
            break;
        }
        y -= h;
        let r = Rect::new(area.right().saturating_sub(w + 1), y, w, h);
        let stripe = Block::new()
            .borders(Borders::LEFT)
            .border_type(BorderType::Thick)
            .border_style(st(t.color).bg(rgb(SURFACE)))
            .style(bg(SURFACE))
            .padding(Padding::new(2, 2, 1, 1));
        f.render_widget(ratatui::widgets::Clear, r);
        f.render_widget(p.block(stripe), r);
        y = y.saturating_sub(1); // a row of air between two notices
    }
}
