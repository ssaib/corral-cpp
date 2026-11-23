//! Child processes (merged output, timeouts, logged runs, stopping them) and the quit signals.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard, Once, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::*;

/// Spawn with stdout and stderr merged into one ordered stream of lines (stderr=STDOUT).
pub fn spawn_merged(mut cmd: Command) -> io::Result<(Child, Receiver<String>)> {
    let (r, w) = io::pipe()?;
    let child = cmd.stdin(Stdio::null()).stdout(w.try_clone()?).stderr(w).spawn()?;
    drop(cmd); // it still holds the write ends: without this the reader never sees EOF
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut r = io::BufReader::new(r);
        let mut buf = vec![];
        while r.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
            if tx.send(String::from_utf8_lossy(&buf).trim_end().to_string()).is_err() {
                break;
            }
            buf.clear();
        }
    });
    Ok((child, rx))
}

pub struct Output {
    pub ok: bool,
    pub code: i32, // see exit_code
    pub stdout: String,
    pub stderr: String,
}

/// subprocess.run(capture_output=True, timeout=…): Err on spawn failure or timeout. A quit signal
/// (`on_quit`) kills the child too, so don't use it from a quit stop.
pub fn capture(cmd: &mut Command, timeout: Duration) -> Result<Output, String> {
    let mut child =
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let slurp = |r: Option<Box<dyn Read + Send>>| {
        thread::spawn(move || {
            let mut s = vec![];
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut s);
            }
            String::from_utf8_lossy(&s).into_owned()
        })
    };
    let out = slurp(child.stdout.take().map(|r| Box::new(r) as _));
    let err = slurp(child.stderr.take().map(|r| Box::new(r) as _));
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if Instant::now() > deadline || quit_requested() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("timeout".into());
        }
        thread::sleep(Duration::from_millis(20));
    };
    Ok(Output {
        ok: status.success(),
        code: exit_code(&status),
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

/// Popen.returncode: the exit code, or -signal when killed by a signal (unix).
pub fn exit_code(s: &ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = s.signal() {
            return -sig;
        }
    }
    s.code().unwrap_or(-1)
}

/// Run a long command (git/cmake) appending its merged output to `log_path` and handing each
/// line to `on_line`; `cancel` turning true (or a quit signal, see `on_quit`) kills it.
/// Err = message for the user.
pub fn run_logged(
    cmd: &[String],
    cwd: &Path,
    log_path: &Path,
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(String),
) -> Result<(), String> {
    let _ = fs::create_dir_all(log_path.parent().unwrap_or(&BASE));
    let mut log = OpenOptions::new().create(true).append(true).open(log_path).ok();
    if let Some(l) = log.as_mut() {
        let _ = writeln!(l, "\n# {}  {}", stamp(), cmd.join(" "));
    }
    let mut c = Command::new(&cmd[0]);
    c.args(&cmd[1..]).current_dir(cwd);
    let (mut child, rx) =
        spawn_merged(c).map_err(|e| trf!("can't start {} ({e})", "impossibile avviare {} ({e})", cmd[0]))?;
    loop {
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(raw) => {
                if let Some(l) = log.as_mut() {
                    let _ = writeln!(l, "{raw}");
                }
                on_line(raw);
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        // ponytail: kills only the direct child; make/ninja/compilers die on SIGPIPE at their next write
        // (or with the terminal's SIGHUP), a process group kill if they ever linger
        if cancel.load(Ordering::Relaxed) || quit_requested() {
            // grandchildren (make, compilers) may keep the pipe open: don't wait for EOF
            let _ = child.kill();
            let _ = child.wait();
            return Err(tr!("cancelled", "annullato").into());
        }
    }
    match child.wait().map_or(-1, |s| exit_code(&s)) {
        0 => Ok(()),
        code => Err(trf!("code {code} · full log: {}", "codice {code} · log completo: {}", log_path.display())),
    }
}

/// Stop the child the way Ctrl+C would: llama-server shuts down gracefully on SIGINT.
/// No Windows twin: CTRL_C_EVENT can't target one process (it hits the whole console, the user's
/// shell included) and the servers run in their own hidden console anyway, so there `stop` kills.
#[cfg(unix)]
pub fn interrupt(child: &Child) {
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
}

// -- quit signals ---------------------------------------------------------------------------------

/// 128 + the signal (unix) or console event (Windows) caught under a `QuitGuard`; 0 = none.
static QUIT: AtomicI32 = AtomicI32::new(0);
type Stop = Box<dyn FnOnce() + Send>;
static STOPS: Mutex<Vec<(usize, Stop)>> = Mutex::new(Vec::new());
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// While one lives, SIGINT/SIGTERM/SIGHUP (Windows: Ctrl+Break, console close, logoff, shutdown) don't
/// kill the process on the spot: a background thread runs the `stop` of every live guard, newest
/// first (stop a server, then restore the terminal), and exits with 128 + signal. It doesn't count on
/// the UI loop, which may be stuck: crossterm 0.28 spins inside event::poll once the terminal hangs up.
/// The loop only has to stop drawing (and dropping screens) once `quit_requested()`.
/// The last drop puts back the previous handlers.
pub struct QuitGuard(usize);

pub fn on_quit(stop: impl FnOnce() + Send + 'static) -> QuitGuard {
    static WATCHER: Once = Once::new();
    WATCHER.call_once(|| {
        thread::spawn(|| {
            while !quit_requested() {
                thread::sleep(Duration::from_millis(50));
            }
            // ponytail: a fixed pause lets an in-flight frame finish before the terminal is restored;
            // a lock around drawing if a frame ever lands after it
            thread::sleep(Duration::from_millis(100));
            let stops = std::mem::take(&mut *lock(&STOPS));
            for (_, stop) in stops.into_iter().rev() {
                stop();
            }
            thread::sleep(Duration::from_millis(300)); // room for log writers to catch the last lines
            std::process::exit(QUIT.load(Ordering::SeqCst)) // the shell's 128 + signal
        });
    });
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let mut stops = lock(&STOPS);
    if stops.is_empty() {
        quit_handlers(true);
    }
    stops.push((id, Box::new(stop)));
    QuitGuard(id)
}

impl Drop for QuitGuard {
    fn drop(&mut self) {
        let mut stops = lock(&STOPS);
        stops.retain(|(id, _)| *id != self.0);
        if stops.is_empty() {
            quit_handlers(false);
        }
    }
}

pub fn quit_requested() -> bool {
    QUIT.load(Ordering::SeqCst) != 0
}

/// The quit signal was a hang-up: the terminal, or the ssh connection, went away.
#[cfg(unix)]
pub fn hung_up() -> bool {
    QUIT.load(Ordering::SeqCst) == 128 + libc::SIGHUP
}

#[cfg(not(unix))]
pub fn hung_up() -> bool {
    false
}

/// Corral runs inside an ssh session: a browser or a clipboard tool would work on this machine,
/// not on the user's.
pub fn over_ssh() -> bool {
    env::var_os("SSH_CONNECTION").is_some() || env::var_os("SSH_TTY").is_some()
}

/// Run `f` while another program has the terminal (an interactive ssh): Ctrl+C is that program's,
/// so here it doesn't count as a quit signal. Unix only: a Windows console in raw mode, as ssh
/// sets it, sends no Ctrl+C event anyway.
pub fn without_interrupt<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(unix)]
    let previous = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
    let out = f();
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGINT, previous);
    }
    out
}

/// `interrupt`, then kill if it's still running after `grace` (Windows: kill right away, see
/// `interrupt`); always reaped.
pub fn stop(child: &Mutex<Child>, grace: Duration) {
    #[cfg(unix)]
    {
        interrupt(&lock(child));
        let t0 = Instant::now();
        while matches!(lock(child).try_wait(), Ok(None)) && t0.elapsed() < grace {
            thread::sleep(Duration::from_millis(50));
        }
    }
    #[cfg(not(unix))]
    let _ = grace;
    let mut c = lock(child);
    let _ = c.kill(); // no-op once it has exited
    let _ = c.wait();
}

/// A poisoned lock still holds usable data here (a child handle, a list).
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(unix)]
const QUIT_SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
#[cfg(unix)]
static PREV: [AtomicUsize; 3] = [const { AtomicUsize::new(libc::SIG_DFL) }; 3];

#[cfg(unix)]
extern "C" fn on_signal(sig: libc::c_int) {
    QUIT.store(128 + sig, Ordering::SeqCst); // an atomic store is all a signal handler may safely do
}

#[cfg(unix)]
fn quit_handlers(on: bool) {
    for (&sig, prev) in QUIT_SIGNALS.iter().zip(&PREV) {
        unsafe {
            if !on {
                libc::signal(sig, prev.load(Ordering::SeqCst));
                continue;
            }
            let old = libc::signal(sig, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
            prev.store(old, Ordering::SeqCst);
            if old == libc::SIG_IGN {
                libc::signal(sig, libc::SIG_IGN); // e.g. under nohup: keep ignoring the hangup
            }
        }
    }
}

#[cfg(windows)]
unsafe extern "system" fn on_ctrl(event: u32) -> i32 {
    QUIT.store(128 + event as i32, Ordering::SeqCst);
    if event >= 2 {
        // close/logoff/shutdown: Windows ends the process as soon as this returns (or ~5 s later
        // anyway), so hold it while the quit thread stops the children and exits
        thread::sleep(Duration::from_secs(10));
    }
    1
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
}

#[cfg(windows)]
fn quit_handlers(on: bool) {
    unsafe { SetConsoleCtrlHandler(Some(on_ctrl), i32::from(on)) };
}

pub fn which(name: &str) -> Option<PathBuf> {
    let exts =
        if cfg!(windows) { env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT".into()) } else { String::new() };
    env::split_paths(&env::var_os("PATH")?)
        .find_map(|dir| exts.split(';').map(|e| dir.join(format!("{name}{e}"))).find(|p| p.is_file()))
}
