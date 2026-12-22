//! Child processes (merged output, timeouts, logged runs, stopping them) and the quit signals.

use std::collections::BTreeMap;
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
/// `interrupt`); always reaped. The kill takes the processes it started too (see `kill_group`).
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
    if matches!(c.try_wait(), Ok(None)) {
        kill_group(c.id());
    }
    let _ = c.kill(); // no-op once it has exited
    let _ = c.wait();
}

/// Kill `pid` and the processes it started: a router's models are child llama-servers, and
/// killing the router alone would leave them running with their memory. Unix: a server runs in
/// its own process group (`server::detach`, inherited by its children unless they make their
/// own), so the group goes in one signal; a process that leads no group gets the signal alone.
/// The group of a dead leader can't be reused while any member lives, so this never reaches
/// strangers. Windows: no groups to signal, the tree goes (see `kill_tree`); not a job object,
/// which would also end a server meant to outlive this Corral. The graceful SIGINT before it
/// goes to the leader alone: a router stops its own models.
pub fn kill_group(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(p) = libc::pid_t::try_from(pid) else { return false };
        p != 0 && (unsafe { libc::kill(-p, libc::SIGKILL) } == 0 || unsafe { libc::kill(p, libc::SIGKILL) } == 0)
    }
    #[cfg(windows)]
    {
        kill_tree(pid)
    }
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

// -- processes by pid ---------------------------------------------------------------------------
//
// A pid alone names a process only while it runs: once it ends the system hands the number to
// the next program. So a pid kept in a file comes with the process's "mark", which a later
// process with the same pid can't share: Linux, its start in clock ticks since boot (unlike the
// wall clock, nobody can set it back); macOS, its start in µs; Windows, its creation time.

/// There is a process `pid` (not necessarily the one you think: see `same_process`). A zombie
/// (ended, its parent hasn't read its exit yet) is not: it runs nothing and holds no memory.
#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    // 0 and the negative numbers would name process groups, not a process
    let Ok(p) = libc::pid_t::try_from(pid) else { return false };
    // EPERM: it is there, it's another user's
    let there =
        p != 0 && (unsafe { libc::kill(p, 0) } == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM));
    there && !zombie(pid)
}

#[cfg(target_os = "linux")]
fn zombie(pid: u32) -> bool {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    parse_stat(&stat).is_some_and(|(state, ..)| state == 'Z')
}

#[cfg(target_os = "macos")]
fn zombie(pid: u32) -> bool {
    mac::bsd_info(pid).is_some_and(|i| i.pbi_status == libc::SZOMB)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn zombie(_pid: u32) -> bool {
    false
}

#[cfg(windows)]
pub fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    if pid == 0 {
        return false;
    }
    match win::open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE) {
        // a handle stays valid after the process ends: only a wait tells
        Some(h) => unsafe { WaitForSingleObject(h.0, 0) == WAIT_TIMEOUT },
        // another user's (or an elevated) process: it is there
        None => unsafe { GetLastError() == ERROR_ACCESS_DENIED },
    }
}

/// The mark of process `pid` (see above); None: gone, or not known on this system.
#[cfg(target_os = "linux")]
pub fn process_mark(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_stat(&stat).map(|(.., ticks)| ticks)
}

#[cfg(target_os = "macos")]
pub fn process_mark(pid: u32) -> Option<u64> {
    let info = mac::bsd_info(pid)?;
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

#[cfg(windows)]
pub fn process_mark(pid: u32) -> Option<u64> {
    win::created(pid)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn process_mark(_pid: u32) -> Option<u64> {
    None
}

/// When process `pid` started, in unix time (for run files written before marks existed).
#[cfg(target_os = "linux")]
pub fn process_started(pid: u32) -> Option<u64> {
    let ticks = process_mark(pid)?;
    let system = fs::read_to_string("/proc/stat").ok()?;
    let boot: u64 = system.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
    let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|&n| n > 0)?;
    Some(boot + ticks / per_second)
}

#[cfg(target_os = "macos")]
pub fn process_started(pid: u32) -> Option<u64> {
    mac::bsd_info(pid).map(|i| i.pbi_start_tvsec)
}

#[cfg(windows)]
pub fn process_started(pid: u32) -> Option<u64> {
    // FILETIME: 100 ns steps since 1601
    win::created(pid).map(|t| (t / 10_000_000).saturating_sub(11_644_473_600))
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn process_started(_pid: u32) -> Option<u64> {
    None
}

/// `pid` still runs and is the process whose mark was taken (0 = no mark was taken: the pid
/// alone decides).
pub fn same_process(pid: u32, mark: u64) -> bool {
    pid_alive(pid) && (mark == 0 || process_mark(pid).is_none_or(|m| m == mark))
}

/// This process's mark (taken once).
pub fn my_mark() -> u64 {
    static MARK: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MARK.get_or_init(|| process_mark(std::process::id()).unwrap_or(0))
}

/// The state, the parent and the start (clock ticks since boot) in a Linux /proc/<pid>/stat
/// line: the fields after the name, which may hold spaces and brackets; state is the 3rd field,
/// ppid the 4th, starttime the 22nd.
#[cfg(any(target_os = "linux", test))]
pub fn parse_stat(stat: &str) -> Option<(char, u32, u64)> {
    let (_, fields) = stat.rsplit_once(')')?;
    let fields: Vec<&str> = fields.split_whitespace().collect();
    let state = fields.first()?.chars().next()?;
    Some((state, fields.get(4 - 3)?.parse().ok()?, fields.get(22 - 3)?.parse().ok()?))
}

/// Every process now, as (pid, parent pid).
#[cfg(target_os = "linux")]
pub fn process_table() -> Vec<(u32, u32)> {
    let mut out = vec![];
    for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        if let Some((_, ppid, _)) = fs::read_to_string(e.path().join("stat")).ok().as_deref().and_then(parse_stat) {
            out.push((pid, ppid));
        }
    }
    out
}

#[cfg(target_os = "macos")]
pub fn process_table() -> Vec<(u32, u32)> {
    let mut pids = vec![0 as libc::c_int; 8192];
    let size = (pids.len() * std::mem::size_of::<libc::c_int>()) as libc::c_int;
    let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    let n = usize::try_from(n).unwrap_or(0).min(pids.len());
    let pids = pids[..n].iter().filter_map(|&p| u32::try_from(p).ok()).filter(|&p| p != 0);
    pids.filter_map(|p| mac::bsd_info(p).map(|i| (p, i.pbi_ppid))).collect()
}

#[cfg(windows)]
pub fn process_table() -> Vec<(u32, u32)> {
    win::table()
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn process_table() -> Vec<(u32, u32)> {
    vec![]
}

/// The processes under `root` in `table` (its children, theirs, …), parents before children.
pub fn descendants(table: &[(u32, u32)], root: u32) -> Vec<u32> {
    let mut out = vec![];
    let mut next = vec![root];
    while let Some(parent) = next.pop() {
        for &(pid, ppid) in table {
            // a pid whose parent is itself (0 on some systems), or a loop: don't walk forever
            if ppid == parent && pid != parent && pid != root && !out.contains(&pid) {
                out.push(pid);
                next.push(pid);
            }
        }
    }
    out
}

/// End process `pid` and every process under it at once (Windows has no process groups to
/// signal, and killing a router alone would leave its models running with their memory). A
/// child counts only if it was created after `pid`: Windows keeps a dead parent's pid in its
/// children's records, and that number may since name another program. False: `pid` was there
/// and could not be ended.
#[cfg(windows)]
pub fn kill_tree(pid: u32) -> bool {
    let Some(root) = win::created(pid) else { return !pid_alive(pid) };
    let under: Vec<u32> =
        descendants(&win::table(), pid).into_iter().filter(|&p| win::created(p).is_some_and(|c| c >= root)).collect();
    let ok = win::terminate(pid);
    for p in under {
        win::terminate(p);
    }
    ok
}

/// The RAM process `pid` holds now (resident set; Windows: working set), in bytes. None: gone,
/// another user's, or not known on this system. Weights llama.cpp maps from the file count once
/// they are read in.
#[cfg(target_os = "linux")]
pub fn process_ram(pid: u32) -> Option<u64> {
    parse_vm_rss(&fs::read_to_string(format!("/proc/{pid}/status")).ok()?)
}

#[cfg(target_os = "macos")]
pub fn process_ram(pid: u32) -> Option<u64> {
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    let buffer = (&raw mut info).cast::<libc::c_void>();
    let read = unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTASKINFO, 0, buffer, size) };
    (read == size).then_some(info.pti_resident_size)
}

#[cfg(windows)]
pub fn process_ram(pid: u32) -> Option<u64> {
    win::working_set(pid)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn process_ram(_pid: u32) -> Option<u64> {
    None
}

/// VmRSS of a /proc/<pid>/status, in bytes (the file says kB).
#[cfg(any(target_os = "linux", test))]
pub fn parse_vm_rss(status: &str) -> Option<u64> {
    let kib = status.lines().find_map(|l| l.strip_prefix("VmRSS:"))?.split_whitespace().next()?;
    kib.parse::<u64>().ok().map(|k| k * 1024)
}

/// Which of `pids` listens on which TCP port (port -> pid). A router's models are servers of
/// their own on ports the router picks (GET /models says which): this tells their processes apart.
#[cfg(target_os = "linux")]
pub fn listeners(pids: &[u32]) -> BTreeMap<u16, u32> {
    let mut by_inode = BTreeMap::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        by_inode
            .extend(parse_proc_tcp(&fs::read_to_string(table).unwrap_or_default()).into_iter().map(|(p, i)| (i, p)));
    }
    let mut out = BTreeMap::new();
    for &pid in pids {
        for fd in fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten() {
            let Ok(link) = fs::read_link(fd.path()) else { continue };
            let inode = link.to_str().and_then(|l| l.strip_prefix("socket:[")?.strip_suffix(']')?.parse::<u64>().ok());
            if let Some(port) = inode.and_then(|i| by_inode.get(&i)) {
                out.insert(*port, pid);
            }
        }
    }
    out
}

#[cfg(target_os = "macos")]
pub fn listeners(pids: &[u32]) -> BTreeMap<u16, u32> {
    if pids.is_empty() {
        return BTreeMap::new();
    }
    let list: Vec<String> = pids.iter().map(u32::to_string).collect();
    let mut c = Command::new("lsof");
    c.args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-Fpn", "-p", &list.join(",")]);
    capture(&mut c, Duration::from_secs(5)).map(|o| parse_lsof(&o.stdout)).unwrap_or_default()
}

#[cfg(windows)]
pub fn listeners(pids: &[u32]) -> BTreeMap<u16, u32> {
    win::listeners().into_iter().filter(|(_, pid)| pids.contains(pid)).collect()
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn listeners(_pids: &[u32]) -> BTreeMap<u16, u32> {
    BTreeMap::new()
}

/// The listening sockets of a /proc/net/tcp (or tcp6) table: (port, inode). The local address
/// is hex "ADDR:PORT", the state 0A is LISTEN, the inode the 10th field.
#[cfg(any(target_os = "linux", test))]
pub fn parse_proc_tcp(text: &str) -> Vec<(u16, u64)> {
    let mut out = vec![];
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (Some(local), Some(&"0A"), Some(inode)) = (f.get(1), f.get(3), f.get(9)) else { continue };
        let port = local.rsplit_once(':').and_then(|(_, p)| u16::from_str_radix(p, 16).ok());
        if let (Some(port), Ok(inode)) = (port, inode.parse::<u64>()) {
            out.push((port, inode));
        }
    }
    out
}

/// `lsof -Fpn` output: "p<pid>" starts a process, "n<address>:<port>" is one of its sockets.
#[cfg(any(target_os = "macos", test))]
pub fn parse_lsof(text: &str) -> BTreeMap<u16, u32> {
    let mut out = BTreeMap::new();
    let mut pid = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.trim().parse::<u32>().ok();
        } else if let (Some(addr), Some(pid)) = (line.strip_prefix('n'), pid)
            && let Some(port) = addr.rsplit_once(':').and_then(|(_, p)| p.trim().parse::<u16>().ok())
        {
            out.insert(port, pid);
        }
    }
    out
}

#[cfg(target_os = "macos")]
mod mac {
    /// Zombies too (pbi_status SZOMB): for the BSD-info flavors the kernel looks among them only
    /// when arg is 1; with 0 a zombie is ESRCH, and `zombie` would call an unreaped child alive.
    pub fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let buffer = (&raw mut info).cast::<libc::c_void>();
        let read = unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 1, buffer, size) };
        (read == size).then_some(info)
    }
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        TerminateProcess,
    };

    /// A handle, closed when dropped.
    pub struct Handle(pub HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    pub fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Option<Handle> {
        let h = unsafe { OpenProcess(access, 0, pid) };
        (!h.is_null()).then_some(Handle(h))
    }

    /// Creation time (FILETIME as one number); None if it can't be opened.
    pub fn created(pid: u32) -> Option<u64> {
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        let ok = unsafe { GetProcessTimes(h.0, &mut created, &mut exited, &mut kernel, &mut user) };
        (ok != 0).then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    pub fn terminate(pid: u32) -> bool {
        open(pid, PROCESS_TERMINATE).is_some_and(|h| unsafe { TerminateProcess(h.0, 1) } != 0)
    }

    /// The working set of `pid`, in bytes.
    pub fn working_set(pid: u32) -> Option<u64> {
        use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let mut c: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let ok = unsafe { K32GetProcessMemoryInfo(h.0, &mut c, c.cb) } != 0;
        ok.then_some(c.WorkingSetSize as u64)
    }

    /// Every listening IPv4 TCP socket: port -> owning pid.
    pub fn listeners() -> std::collections::BTreeMap<u16, u32> {
        use windows_sys::Win32::NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
        };
        const AF_INET: u32 = 2;
        let mut out = std::collections::BTreeMap::new();
        let mut size: u32 = 0;
        // the first call says how big the table is; it may grow before the second
        for _ in 0..3 {
            let mut buf = vec![0u32; (size as usize).div_ceil(4).max(1)];
            let got = unsafe {
                GetExtendedTcpTable(buf.as_mut_ptr().cast(), &mut size, 0, AF_INET, TCP_TABLE_OWNER_PID_LISTENER, 0)
            };
            if got != 0 {
                continue; // ERROR_INSUFFICIENT_BUFFER: `size` is the new size
            }
            let n = buf[0] as usize;
            let row = std::mem::size_of::<MIB_TCPROW_OWNER_PID>() / 4;
            for i in 0..n {
                let Some(r) = buf.get(1 + i * row..1 + (i + 1) * row) else { break };
                // dwLocalPort: network byte order in the low 16 bits; r[5] = dwOwningPid
                out.insert(u16::from_be((r[2] & 0xffff) as u16), r[5]);
            }
            break;
        }
        out
    }

    pub fn table() -> Vec<(u32, u32)> {
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE {
            return vec![];
        }
        let snap = Handle(snap);
        let mut out = vec![];
        let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = unsafe { Process32FirstW(snap.0, &mut e) } != 0;
        while more {
            out.push((e.th32ProcessID, e.th32ParentProcessID));
            more = unsafe { Process32NextW(snap.0, &mut e) } != 0;
        }
        out
    }
}

pub fn which(name: &str) -> Option<PathBuf> {
    let exts =
        if cfg!(windows) { env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT".into()) } else { String::new() };
    env::split_paths(&env::var_os("PATH")?)
        .find_map(|dir| exts.split(';').map(|e| dir.join(format!("{name}{e}"))).find(|p| p.is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_trees_from_proc_stat_lines() {
        // the name may hold spaces and brackets: the fields count from the last ')'
        let stat = "4242 (llama-server (a) b) S 100 4242 4242 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 3 0 987654 \
                    1000 10 18446744073709551615";
        assert_eq!(parse_stat(stat), Some(('S', 100, 987654)));
        assert_eq!(parse_stat("garbage"), None);
        assert_eq!(parse_stat("1 (x) S"), None);
        let table = [(100, 1), (200, 100), (300, 200), (400, 100), (500, 1), (100, 100)];
        let mut under = descendants(&table, 100);
        under.sort_unstable();
        assert_eq!(under, [200, 300, 400]);
        assert!(descendants(&table, 300).is_empty());
        // a loop in a (corrupt) table ends
        assert_eq!(descendants(&[(1, 2), (2, 1)], 1), [2]);
    }

    #[test]
    fn memory_and_listening_ports_from_the_system_tables() {
        assert_eq!(parse_vm_rss("Name:\tllama-server\nVmRSS:\t  204800 kB\nVmSwap: 0 kB\n"), Some(200 << 20));
        assert_eq!(parse_vm_rss("Name: x\n"), None);
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:CF45 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 812345 1 0 20 0
   1: 0100007F:1F90 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 812399 1 0 20 0
   2: 00000000000000000000000001000000:1F90 00000000000000000000000000000000:0000 0A 0:0 00:0 0 1000 0 7 1";
        assert_eq!(parse_proc_tcp(tcp), [(0xCF45, 812345), (8080, 7)], "only LISTEN sockets");
        let lsof = "p4242\nn127.0.0.1:53093\np4243\nn*:53094\nn[::1]:53095\nnot a line\n";
        assert_eq!(parse_lsof(lsof), BTreeMap::from([(53093, 4242), (53094, 4243), (53095, 4243)]));
        // this process's own RAM, and a port it listens on
        if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            assert!(process_ram(std::process::id()).is_some_and(|b| b > 1 << 20));
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            assert_eq!(listeners(&[std::process::id()]).get(&port), Some(&std::process::id()));
            assert!(listeners(&[]).is_empty());
        }
        assert_eq!(process_ram(0), None);
    }

    #[test]
    fn this_process_and_its_children() {
        let me = std::process::id();
        assert!(pid_alive(me) && !pid_alive(0));
        assert!(same_process(me, my_mark()));
        assert!(same_process(me, 0));
        if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            assert!(my_mark() != 0);
            assert!(!same_process(me, my_mark() + 1));
            assert!(process_started(me).is_some_and(|t| t <= unix_now()));
        }
        // Windows: cmd runs ping as its own child, and the kill takes both
        let mut c = Command::new(if cfg!(windows) { "cmd" } else { "sleep" });
        if cfg!(windows) {
            c.args(["/C", "ping", "-n", "30", "127.0.0.1"]);
        } else {
            c.arg("30");
        }
        let mut child = c.stdout(Stdio::null()).spawn().unwrap();
        thread::sleep(Duration::from_millis(500));
        let mut tree = vec![child.id()];
        if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            assert!(descendants(&process_table(), me).contains(&child.id()));
            tree.extend(descendants(&process_table(), child.id()));
        }
        // each one's mark before the kill: a pid freed by it may name a new process at once (Windows
        // reuses them quickly), which is not the one killed
        let marked: Vec<(u32, u64)> = tree.iter().map(|&p| (p, process_mark(p).unwrap_or(0))).collect();
        assert!(kill_group(child.id()));
        let _ = child.wait();
        thread::sleep(Duration::from_millis(300));
        let left: Vec<u32> =
            marked.iter().filter(|&&(p, mark)| mark != 0 && same_process(p, mark)).map(|m| m.0).collect();
        assert!(left.is_empty(), "{left:?} of {marked:?}");
        if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            assert!(marked[0].1 != 0, "the child itself was marked: {marked:?}");
        }
    }

    /// A child that ended but isn't reaped yet (a server the CLI started, killed in the same test
    /// process) is a zombie: gone, even though its pid still answers kill(pid, 0).
    #[cfg(unix)]
    #[test]
    fn an_unreaped_child_is_gone() {
        let mut child = Command::new("true").spawn().unwrap();
        let pid = child.id();
        let t0 = Instant::now();
        while pid_alive(pid) && t0.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(20));
        }
        let alive = pid_alive(pid);
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, 0, "still a zombie: not reaped");
        let _ = child.wait();
        assert!(!alive, "a zombie is not alive");
    }
}
