//! The commands that work without the full-screen interface: start, list, watch and stop servers
//! (a router's models too), and turn one into a service that starts with the computer (systemd on
//! Linux, launchd on macOS, the Task Scheduler on Windows).
//! A server started here leaves a run file like the interface's, so each one sees the other's.
//! They are also how the Corral of another computer works this one over ssh (see `remote`):
//! `status --json`, `models --json`, `start`, `stop`, and `watch` and `rpc`, which only that one
//! uses.

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::common::*;
use crate::fleet::{self, Dev, Fleet, Item, Kind, MemSource};
use crate::server::{self, Launch, RunFile, Server};
use crate::{agent, gpu, installs, models, preset, remote, router};

/// The commands' part of `corral --help`.
pub fn help() -> &'static str {
    crate::lang::pick([HELP_EN, HELP_IT])
}

const HELP_EN: &str = "\
commands, without the interface:
  corral start <model> [--preset NAME]     start a model and wait until it's ready
  corral start --profile NAME              start a multi-model profile
                 --foreground              stay with the server until it ends (for services, and
                                           for a preset that uses other hosts' GPUs); a router's
                                           rules (pin, idle time) apply while it runs; one
                                           running already is the one it stays with
                 --another                 start it even if it's running already (on another
                                           port); without it, a running one is an error
                 --service NAME            what a Windows service's task runs: --foreground,
                                           tried again 3 times a minute apart after a crash,
                                           no console, its output in logs/service-NAME.log
  corral status [--json | --prom]          the running servers (and each router's models);
                                           --prom: in the Prometheus text format, per model
                                           (labels server, pid, model, host), only what is known
  corral ps [--json]                       every running model, each router's under it: memory
                                           (and where the figure comes from), context, slots,
                                           queue, tok/s; n/a where not known, never 0
  corral top [--once]                      requests in progress (+ queued) and tok/s of every
                                           model, every 2 s
                                           (plain text, also over SSH; Ctrl+C exits)
  corral models [--json]                   the models (with their presets) and the profiles to start
  corral load <profile> <model-id>         load a model of a running multi-model profile
  corral unload <profile> <model-id>       unload it (the model: its id, or its file's name or a
                                           part of it, e.g. Q8_0)
  corral restart <name|port|pid> | --pid N stop a server and start it again with the preset it
                                           was started with (a router: its profile)
  corral stop <name|port|pid> | --pid N | --all
                                           stop a server (a part of the name will do, or of its
                                           model's file, e.g. Q8_0; a pid wins over a port), or
                                           all of them; a service's isn't started again
  corral service install <model> [--preset NAME] | --profile NAME
                                           start it with the computer, and again if it crashes
                                           (Windows: a Task Scheduler task that starts corral.exe
                                           at logon; a console window may flash then. Windows
                                           Defender may flag an unsigned corral.exe that registers
                                           itself to start at logon: if it does, use a signed
                                           release or build your own, or don't use the service)
  corral service list                      the installed services
  corral service remove <name>             remove a service (and stop its server)
  <model>: the file's path, or its name or a part of it (e.g. qwen3-8b)";

const HELP_IT: &str = "\
comandi, senza interfaccia:
  corral start <modello> [--preset NOME]   avvia un modello e aspetta che sia pronto
  corral start --profile NOME              avvia un profilo multi-modello
                 --foreground              resta con il server fino alla fine (per i servizi, e
                                           per un preset che usa le GPU di altri host); le regole
                                           di un router (fissato, inattività) valgono finché gira;
                                           se è già attivo resta con quello
                 --another                 avvialo anche se è già attivo (su un'altra porta);
                                           senza, uno già attivo è un errore
                 --service NOME            ciò che esegue l'attività di un servizio Windows:
                                           --foreground, riprova 3 volte a un minuto di distanza
                                           se cade, senza console, output in logs/service-NOME.log
  corral status [--json | --prom]          i server attivi (e i modelli di ogni router);
                                           --prom: nel formato testo di Prometheus, per modello
                                           (etichette server, pid, model, host), solo ciò che si sa
  corral ps [--json]                       tutti i modelli attivi, quelli di un router sotto di lui:
                                           memoria (e da dove viene il dato), contesto, slot,
                                           coda, tok/s; n/d dove non si sa, mai 0
  corral top [--once]                      richieste in corso (+ in coda) e tok/s di ogni
                                           modello, ogni 2 s
                                           (testo semplice, anche via SSH; Ctrl+C esce)
  corral models [--json]                   i modelli (con i loro preset) e i profili da avviare
  corral load <profilo> <id-modello>       carica un modello di un profilo multi-modello attivo
  corral unload <profilo> <id-modello>     lo scarica (il modello: il suo id, o il nome del suo
                                           file o una sua parte, es. Q8_0)
  corral restart <nome|porta|pid> | --pid N
                                           ferma un server e lo riavvia con il preset con cui era
                                           partito (un router: il suo profilo)
  corral stop <nome|porta|pid> | --pid N | --all
                                           ferma un server (anche una parte del nome, o del file
                                           del modello, es. Q8_0; un pid vale più di una porta),
                                           o tutti; quello di un servizio non riparte
  corral service install <modello> [--preset NOME] | --profile NOME
                                           lo avvia con il computer e lo riavvia se cade
                                           (Windows: un'attività dell'Utilità di pianificazione che
                                           avvia corral.exe all'accesso; una finestra di console può
                                           comparire per un attimo. Windows Defender può segnalare
                                           un corral.exe non firmato che si registra per partire
                                           all'accesso: se succede, usa una release firmata o
                                           compilala tu, o non usare il servizio)
  corral service list                      i servizi installati
  corral service remove <nome>             toglie un servizio (e ferma il suo server)
  <modello>: il percorso del file, o il nome o una sua parte (es. qwen3-8b)";

/// How a command failed.
enum Fail {
    /// wrong words on the command line: the help, exit code 2 (as for an unknown option)
    Usage(String),
    /// exit code 1
    Error(String),
}

impl From<String> for Fail {
    fn from(e: String) -> Self {
        Fail::Error(e)
    }
}

impl From<&str> for Fail {
    fn from(e: &str) -> Self {
        Fail::Error(e.into())
    }
}

/// Runs `corral <command> …`; None when the first word isn't a command (the interface starts).
pub fn run(args: &[String]) -> Option<ExitCode> {
    let (command, rest) = args.split_first()?;
    let result = match command.as_str() {
        "start" => start(rest),
        "status" => status(rest),
        "models" => list_models(rest),
        "stop" => stop(rest),
        "ps" => list_running(rest),
        "top" => top(rest),
        "load" => load_unload(rest, true),
        "unload" => load_unload(rest, false),
        "restart" => restart(rest),
        "watch" => watch(rest),
        "rpc" => rpc(rest),
        "service" => service(rest),
        _ => return None,
    };
    Some(match result {
        Ok(code) => code,
        Err(Fail::Usage(msg)) => {
            eprintln!("corral {command}: {msg}\n\n{}", help());
            ExitCode::from(2)
        }
        Err(Fail::Error(msg)) => {
            eprintln!("corral {command}: {msg}");
            ExitCode::FAILURE
        }
    })
}

// -- the words of a command ---------------------------------------------------------------------

/// A command's words: the options with a value, the bare flags, and the rest in order.
struct Words {
    plain: Vec<String>,
    values: BTreeMap<String, String>,
    flags: HashSet<String>,
}

/// Sort `rest` into the options a command knows; any other word starting with - is an error.
fn split(rest: &[String], with_value: &[&str], bare: &[&str]) -> Result<Words, Fail> {
    let mut words = Words { plain: vec![], values: BTreeMap::new(), flags: HashSet::new() };
    let mut i = 0;
    while i < rest.len() {
        let word = &rest[i];
        i += 1;
        if with_value.contains(&word.as_str()) {
            let value =
                rest.get(i).ok_or_else(|| Fail::Usage(trf!("{word} needs a value", "{word} vuole un valore")))?;
            words.values.insert(word.clone(), value.clone());
            i += 1;
        } else if bare.contains(&word.as_str()) {
            words.flags.insert(word.clone());
        } else if word.starts_with('-') {
            return Err(Fail::Usage(trf!("unknown option: {word}", "opzione sconosciuta: {word}")));
        } else {
            words.plain.push(word.clone());
        }
    }
    Ok(words)
}

/// What `start` and `service install` act on.
enum Target {
    Profile(String),
    Model { path: PathBuf, preset: Option<String> },
}

/// The target the words name: `--profile NAME`, or a model with an optional `--preset NAME`.
fn target(state: &State, words: &Words) -> Result<Target, Fail> {
    let preset = words.values.get("--preset").cloned();
    if let Some(name) = words.values.get("--profile") {
        if !words.plain.is_empty() || preset.is_some() {
            return Err(Fail::Usage(
                tr!(
                    "--profile doesn't go with a model or --preset",
                    "--profile non va insieme a un modello o a --preset"
                )
                .into(),
            ));
        }
        if !state.routers.contains_key(name) {
            let names: Vec<&str> = state.routers.keys().map(String::as_str).collect();
            return Err(trf!(
                "no profile «{name}» (profiles: {})",
                "nessun profilo «{name}» (profili: {})",
                or_none(&names)
            )
            .into());
        }
        return Ok(Target::Profile(name.clone()));
    }
    let [query] = &words.plain[..] else {
        return Err(Fail::Usage(tr!("name a model, or --profile NAME", "indica un modello, o --profile NOME").into()));
    };
    let path = find_model(state, query)?;
    if let Some(name) = &preset {
        let names = preset::preset_names(state, &path);
        if !names.contains(name) {
            let model = fname(&ps(&path)).to_string();
            return Err(trf!(
                "{model} has no preset «{name}» (presets: {})",
                "{model} non ha un preset «{name}» (preset: {})",
                names.join(", ")
            )
            .into());
        }
    }
    Ok(Target::Model { path, preset })
}

impl Target {
    /// Short name, for the service: the profile, or the model's alias (and the preset, if given).
    fn name(&self) -> String {
        match self {
            Target::Profile(name) => name.clone(),
            Target::Model { path, preset: None } => preset::base_alias(path),
            Target::Model { path, preset: Some(p) } => format!("{}-{p}", preset::base_alias(path)),
        }
    }

    /// For the service's description.
    fn describe(&self) -> String {
        match self {
            Target::Profile(name) => trf!("multi-model profile «{name}»", "profilo multi-modello «{name}»"),
            Target::Model { path, preset: None } => fname(&ps(path)).to_string(),
            Target::Model { path, preset: Some(p) } => format!("{}, preset «{p}»", fname(&ps(path))),
        }
    }

    /// The words after `corral start` that start it again.
    fn start_words(&self) -> Vec<String> {
        match self {
            Target::Profile(name) => vec!["--profile".into(), name.clone()],
            Target::Model { path, preset } => {
                let mut words = vec![ps(path)];
                if let Some(p) = preset {
                    words.push("--preset".into());
                    words.push(p.clone());
                }
                words
            }
        }
    }

    /// The model files it starts: the model, or each model of the profile.
    fn models(&self, state: &State) -> Vec<PathBuf> {
        match self {
            Target::Profile(name) => {
                let entries = state.routers.get(name).map(|p| p.models.clone()).unwrap_or_default();
                entries.into_iter().map(|e| PathBuf::from(e.model)).collect()
            }
            Target::Model { path, .. } => vec![path.clone()],
        }
    }

    /// Its server among `runs`, if it runs: a profile's router, a model's single-model server
    /// (whatever its preset: what the interface asks about too).
    fn running(&self, runs: Vec<RunFile>) -> Option<RunFile> {
        runs.into_iter().find(|r| match self {
            Target::Profile(name) => r.info.router && r.info.alias == *name,
            Target::Model { path, .. } => !r.info.router && r.info.model == ps(path),
        })
    }

    /// What to start, and the hosts whose GPUs it uses (a model's preset may name some).
    fn launch(&self, state: &State, inst: &installs::Install, version: &str) -> Result<(Launch, Vec<String>), String> {
        match self {
            Target::Profile(name) => Ok((server::profile_launch(state, inst, version, name)?, vec![])),
            Target::Model { path, preset } => {
                // none named: the one selected in the interface
                let name = preset.clone().unwrap_or_else(|| preset::preset_name(state, path));
                let values = preset::get_named(state, path, &name);
                let mut launch = server::model_launch(inst, version, path, &values);
                server::name_preset(&mut launch, &name); // for `corral restart`
                Ok((launch, preset::rpc_hosts(&values)))
            }
        }
    }
}

/// The model `query` names: a file path, or among the models Corral sees (ignoring case) the
/// file name, the name without .gguf, or else a part of the name only one of them has.
fn find_model(state: &State, query: &str) -> Result<PathBuf, String> {
    let as_path = Path::new(query);
    if as_path.is_file() {
        return Ok(std::path::absolute(as_path).unwrap_or_else(|_| as_path.to_path_buf()));
    }
    let wanted = query.to_lowercase();
    let all = models::scan(state);
    let name = |m: &models::Local| fname(&ps(&m.path)).to_lowercase();
    let exact: Vec<&models::Local> =
        all.iter().filter(|m| name(m) == wanted || name(m) == format!("{wanted}.gguf")).collect();
    let found = if exact.is_empty() { all.iter().filter(|m| name(m).contains(&wanted)).collect() } else { exact };
    match found[..] {
        [one] => Ok(one.path.clone()),
        [] => {
            let names: Vec<&str> = all.iter().take(12).map(|m| fname_of(&m.path)).collect();
            Err(trf!("no model «{query}» (models: {})", "nessun modello «{query}» (modelli: {})", or_none(&names)))
        }
        _ => {
            let paths: Vec<String> = found.iter().map(|m| format!("  {}", ps(&m.path))).collect();
            Err(trf!(
                "«{query}» matches {} models: write more of the name, or the path\n{}",
                "«{query}» indica {} modelli: scrivi di più, o il percorso\n{}",
                found.len(),
                paths.join("\n")
            ))
        }
    }
}

fn fname_of(p: &Path) -> &str {
    p.file_name().and_then(|n| n.to_str()).unwrap_or("?")
}

/// "a, b, c", or "none".
fn or_none(names: &[&str]) -> String {
    if names.is_empty() { tr!("none", "nessuno").into() } else { names.join(", ") }
}

// -- start / status / stop ---------------------------------------------------------------------

fn start(rest: &[String]) -> Result<ExitCode, Fail> {
    let words = split(rest, &["--preset", "--profile", "--service"], &["--foreground", "--another"])?;
    match words.values.get("--service") {
        Some(name) => {
            leave_console(name);
            service_loop(|| start_once(&words), SERVICE_RETRY_WAIT)
        }
        None => start_once(&words),
    }
}

/// A service's crashes in a row before it gives up (its task's script did this before, see
/// `service_loop`), and the wait before each new try.
const SERVICE_RETRIES: usize = 3;
const SERVICE_RETRY_WAIT: Duration = if cfg!(test) { Duration::ZERO } else { Duration::from_secs(60) };

/// `start … --foreground --service NAME`, what a Windows service's task runs: `once` (the
/// server, in the foreground) again after a crash or a failed start, `SERVICE_RETRIES` times at
/// most, `wait` apart; a stop asked for (or a server that ended with 0) ends it with success, not
/// tried again. The Task Scheduler's own "restart on failure" only covers a task that couldn't
/// start at all.
fn service_loop(mut once: impl FnMut() -> Result<ExitCode, Fail>, wait: Duration) -> Result<ExitCode, Fail> {
    let mut failures = 0;
    loop {
        match once() {
            Ok(code) if code == ExitCode::SUCCESS => return Ok(code),
            Ok(_) => {}
            Err(Fail::Usage(e)) => return Err(Fail::Usage(e)), // wrong words: no use trying again
            Err(Fail::Error(e)) => eprintln!("corral start: {e}"),
        }
        failures += 1;
        if failures > SERVICE_RETRIES {
            eprintln!(
                "{}",
                trf!(
                    "failed {failures} times in a row: not tried again",
                    "fallito {failures} volte di fila: non riprovo"
                )
            );
            return Ok(ExitCode::FAILURE);
        }
        eprintln!(
            "{}",
            trf!(
                "trying again in {}s ({failures}/{SERVICE_RETRIES})",
                "riprovo fra {}s ({failures}/{SERVICE_RETRIES})",
                wait.as_secs()
            )
        );
        thread::sleep(wait);
    }
}

/// A service's corral.exe, started by the Task Scheduler at logon, gets a console window of its
/// own (a console program): it lets go of it at once (the window may flash), and what it says
/// goes to logs/service-NAME.log. No hidden-window tricks (conhost --headless, scripts): Windows
/// Defender took them for malware persistence. Elsewhere, or in the tests: nothing.
fn leave_console(name: &str) {
    #[cfg(all(windows, not(test)))]
    {
        use std::os::windows::io::IntoRawHandle;
        use windows_sys::Win32::System::Console::{FreeConsole, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
        unsafe { FreeConsole() };
        let name: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
        let path = logs().join(format!("service-{name}.log"));
        if let Ok(file) = fs::OpenOptions::new().create(true).append(true).open(path) {
            // std looks the handles up at every write; never closed: the process's output to the end
            let h = file.into_raw_handle();
            unsafe {
                SetStdHandle(STD_OUTPUT_HANDLE, h);
                SetStdHandle(STD_ERROR_HANDLE, h);
            }
        }
    }
    #[cfg(not(all(windows, not(test))))]
    let _ = name;
}

fn start_once(words: &Words) -> Result<ExitCode, Fail> {
    let (mut state, problem) = load_state();
    if let Some(p) = problem {
        eprintln!("{} {p}", tr!("warning:", "attenzione:"));
    }
    let target = target(&state, words)?;
    let inst = installs::active(&state).ok_or(tr!(
        "no llama.cpp install: add one from `corral`",
        "nessuna installazione di llama.cpp: aggiungine una da `corral`"
    ))?;
    // used now, as when the interface starts it (the disk screen's "not used for a while")
    for model in target.models(&state) {
        preset::mark_used(&mut state, &model);
    }
    if let Err(e) = save_state(&state) {
        eprintln!("{} {e}", tr!("warning:", "attenzione:"));
    }
    let in_foreground = words.flags.contains("--foreground") || words.values.contains_key("--service");
    // running already: a second copy only when asked for; a service started again stays with it
    if !words.flags.contains("--another")
        && let Some(r) = target.running(server::running_now())
    {
        let port = r.info.endpoint.rsplit(':').next().unwrap_or("?").to_string();
        let (alias, pid) = (r.info.alias.clone(), r.pid);
        if in_foreground && let Some(s) = Server::take_on(r) {
            let msg = trf!(
                "{alias} is running already on :{port} (pid {pid}): staying with it",
                "{alias} è già attivo su :{port} (pid {pid}): resto con lui"
            );
            println!("{msg}");
            return Ok(foreground(s, state));
        }
        let msg = trf!(
            "{alias} is already running on :{port} (pid {pid}); --another starts another copy",
            "{alias} è già attivo su :{port} (pid {pid}); --another ne avvia un'altra copia"
        );
        return Err(msg.into());
    }
    let version = installs::version(&inst);
    let (mut launch, hosts) = target.launch(&state, &inst, &version)?;
    let mut links = vec![];
    if !hosts.is_empty() {
        if !in_foreground {
            let msg = trf!(
                "it uses the GPUs of {}: the links live with this command, so it needs --foreground",
                "usa le GPU di {}: i collegamenti vivono con questo comando, quindi serve --foreground",
                hosts.join(", ")
            );
            return Err(msg.into());
        }
        println!("{}", trf!("linking the GPUs of {}…", "collego le GPU di {}…", hosts.join(", ")));
        links = remote::rpc_links(&hosts)?;
        server::add_rpc(&mut launch, &links, &version)?;
    }
    for note in &launch.notes {
        eprintln!("{} {note}", tr!("warning:", "attenzione:"));
    }
    let mut s = Server::start(&launch, links)?;
    let log = s.log_path().display().to_string();
    println!("{}", trf!("starting {} · pid {} · log {log}", "avvio {} · pid {} · log {log}", launch.info.alias, s.pid));
    if in_foreground {
        s.set_foreground(); // for `corral restart`: a service's server restarts with its service
        return Ok(foreground(s, state));
    }
    s.set_keep(true); // it outlives this command: `corral stop` or the interface stop it
    println!(
        "{}",
        tr!(
            "waiting until it's ready (Ctrl+C stops waiting, the server keeps running)…",
            "aspetto che sia pronto (Ctrl+C smette di aspettare, il server resta attivo)…"
        )
    );
    Ok(wait_ready(&mut s))
}

/// Wait until the server answers, or ends: a script can send its first request right after.
fn wait_ready(s: &mut Server) -> ExitCode {
    loop {
        s.pump();
        if !s.running() {
            let code = s.dash.exit_code.unwrap_or(-1);
            eprintln!(
                "{}",
                trf!(
                    "llama-server stopped before it was ready (code {code}); end of the log:",
                    "llama-server si è fermato prima di essere pronto (codice {code}); fine del log:"
                )
            );
            for line in last_lines(s.log_path(), 15) {
                eprintln!("  {line}");
            }
            return ExitCode::FAILURE;
        }
        if s.dash.m.health == "ok" {
            println!("{} {}/v1", tr!("ready:", "pronto:"), s.base);
            return ExitCode::SUCCESS;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// Stay with the server until it ends, for a service manager watching this process: the
/// server's exit code becomes ours, so a crash is a failure that gets restarted; a stop someone
/// asked for (`corral stop`, the interface: the stop marker, see `server::stop_pid_checked`) is
/// a success, which no service manager restarts. SIGTERM (the service stopping) stops the server
/// the graceful way first: the quit guard of `Server`. A router's rules (pin, ttl) are applied
/// here, the profile's as saved now and again whenever state.json changes.
fn foreground(mut s: Server, state: State) -> ExitCode {
    let state_file = BASE.join("state.json");
    let modified = || fs::metadata(&state_file).and_then(|m| m.modified()).ok();
    fleet::apply_rules(std::slice::from_mut(&mut s), &state);
    let (mut seen, mut checked) = (modified(), Instant::now());
    let mut ready = false;
    while s.running() {
        s.pump();
        if !ready && s.dash.m.health == "ok" {
            println!("{} {}/v1", tr!("ready:", "pronto:"), s.base);
            ready = true;
        }
        if s.dash.info.router && checked.elapsed() >= RULES_EVERY {
            checked = Instant::now();
            let now = modified();
            // half written (a hand edit), or unreadable: the rules as they were, and a look again later
            if now != seen
                && let Some(state) = state_as_saved(&state_file)
            {
                seen = now;
                fleet::apply_rules(std::slice::from_mut(&mut s), &state);
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
    let code = s.dash.exit_code.unwrap_or(-1);
    eprintln!("{}", trf!("llama-server ended, code {code}", "llama-server terminato, codice {code}"));
    if quit_requested() {
        // a signal stopped it (the service stopping): the quit thread ends the process with 128 +
        // the signal, as for any other program; the links to other hosts' GPUs close first
        drop(s);
        loop {
            thread::park();
        }
    }
    if s.stop_was_asked() {
        // Windows' stop is a kill (code 1): not a crash for the service to restart
        eprintln!("{}", tr!("stopped on request: not restarted", "fermato su richiesta: non lo riavvio"));
        return ExitCode::SUCCESS;
    }
    if code == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// state.json as it is now; None: it can't be read or parsed. Unlike `load_state` it never moves
/// the file aside: a service reads it whenever it changes, maybe while someone is writing it.
pub(crate) fn state_as_saved(path: &Path) -> Option<State> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// How often `foreground` looks whether the rules changed in state.json.
const RULES_EVERY: Duration = Duration::from_secs(5);

/// The last `n` lines of a log file.
fn last_lines(path: &Path, n: usize) -> Vec<String> {
    let text = server::read_tail(path, 16 << 10);
    let lines: Vec<&str> = text.lines().collect();
    let first = lines.len().saturating_sub(n);
    lines[first..].iter().map(|l| l.to_string()).collect()
}

/// "40s", "7m", "2h05" since the unix time `t`.
fn since(t: u64) -> String {
    ago(unix_now().saturating_sub(t))
}

fn status(rest: &[String]) -> Result<ExitCode, Fail> {
    let words = split(rest, &[], &["--json", "--prom"])?;
    if !words.plain.is_empty() {
        return Err(Fail::Usage(trf!("one word too many: {}", "parola in più: {}", words.plain[0])));
    }
    let (json, prom) = (words.flags.contains("--json"), words.flags.contains("--prom"));
    if json && prom {
        return Err(Fail::Usage(tr!("--json or --prom, not both", "--json o --prom, non entrambi").into()));
    }
    let servers = server::running_now();
    if json {
        let (state, _) = load_state();
        println!("{}", serde_json::to_string_pretty(&status_json(&servers, &state)).unwrap_or_default());
        return Ok(ExitCode::SUCCESS);
    }
    if prom {
        print!("{}", prom_text(&fleet_now(), &this_host()));
        return Ok(ExitCode::SUCCESS);
    }
    if servers.is_empty() {
        println!("{}", tr!("no servers running", "nessun server attivo"));
        return Ok(ExitCode::SUCCESS);
    }
    print!("{}", status_table(&servers, &sample(&servers)));
    Ok(ExitCode::SUCCESS)
}

/// `corral status`'s table: a line per server (`live`: what each answered, in the same order),
/// and under a router the state of each of its models.
pub(crate) fn status_table(servers: &[RunFile], live: &[Live]) -> String {
    let head = if crate::lang::italian() {
        ["PID", "NOME", "INDIRIZZO", "STATO", "DA", "MODELLO"]
    } else {
        ["PID", "NAME", "ADDRESS", "STATE", "UP", "MODEL"]
    };
    let [pid, name, address, state, up, model] = head;
    let mut out = format!("{pid:<8} {name:<24} {address:<26} {state:<13} {up:<6} {model}\n");
    for (r, l) in servers.iter().zip(live) {
        // a router's "model" is already a count ("3 models")
        let model = if r.info.router { r.info.model.clone() } else { fname(&r.info.model).to_string() };
        let name = clip(&r.info.alias, 24);
        let health = health_text(l.health);
        out += &format!("{:<8} {name:<24} {:<26} {health:<13} {:<6} {model}\n", r.pid, r.base, since(r.started));
        for m in &l.models {
            // the model's state under the server's
            out += &format!("{:<8} {:<24} {:<26} {}\n", "", clip(&format!("  · {}", m.id), 24), "", model_state(m));
        }
    }
    out
}

/// `corral status --json`: this Corral, the GPUs and the running servers. The Corral of another
/// computer reads it over ssh (`remote::Status`). No API key in it: that goes only through `watch`.
pub fn status_json(servers: &[RunFile], state: &State) -> Value {
    let (gpus, _) = gpu::gpus(0);
    let mut rows = vec![];
    for (r, live) in servers.iter().zip(sample(servers)) {
        let health = live.health;
        // a router's models as clients see them: the other computer makes their configs
        let profile = state.routers.get(&r.info.alias).filter(|_| r.info.router);
        let served = profile.map(|p| agent::target(state, &r.info.alias, p, Some(&r.base)).models).unwrap_or_default();
        rows.push(json!({
            "pid": r.pid,
            "name": r.info.alias,
            "url": r.base,
            "model": r.info.model,
            "router": r.info.router,
            "health": health,
            "started": r.started,
            "keep": r.keep,
            "log": ps(&r.log),
            "info": r.info,
            "served": served,
            // the Corral process that started it (0 = not recorded)
            "owner": r.owner,
            // a router's models as it reports them (GET /models): id, state, failed, exit_code
            "models": models_json_of(&live.models),
        }));
    }
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": env::consts::OS,
        "arch": env::consts::ARCH,
        "gpus": gpus,
        "servers": rows,
    })
}

/// `corral models [--json]`: what `start` can start here.
fn list_models(rest: &[String]) -> Result<ExitCode, Fail> {
    let words = split(rest, &[], &["--json"])?;
    if let Some(extra) = words.plain.first() {
        return Err(Fail::Usage(trf!("one word too many: {extra}", "parola in più: {extra}")));
    }
    let (state, _) = load_state();
    if words.flags.contains("--json") {
        println!("{}", serde_json::to_string_pretty(&models_json(&state)).unwrap_or_default());
        return Ok(ExitCode::SUCCESS);
    }
    let found = models::scan(&state);
    if found.is_empty() {
        println!(
            "{}",
            tr!(
                "no models: download one with `corral` (Hugging Face) or add a folder",
                "nessun modello: scaricane uno con `corral` (Hugging Face) o aggiungi una cartella"
            )
        );
    } else {
        let [model, size, presets] = if crate::lang::italian() {
            ["MODELLO", "DIMENSIONE", "PRESET (* = in uso)"]
        } else {
            ["MODEL", "SIZE", "PRESETS (* = in use)"]
        };
        println!("{model:<50} {size:>10}  {presets}");
    }
    for m in &found {
        let current = preset::preset_name(&state, &m.path);
        let mut names = vec![];
        for name in preset::preset_names(&state, &m.path) {
            names.push(if name == current { format!("{name}*") } else { name });
        }
        println!("{:<50} {:>10}  {}", clip(fname_of(&m.path), 50), size(m.size), names.join(", "));
    }
    if !state.routers.is_empty() {
        println!("\n{}", tr!("PROFILES (corral start --profile NAME)", "PROFILI (corral start --profile NOME)"));
        for (name, p) in &state.routers {
            println!("  {name:<30} {}", router::count(p.models.len()));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `corral models --json`: the models with their presets, and the profiles.
pub fn models_json(state: &State) -> Value {
    let mut found = vec![];
    for m in models::scan(state) {
        found.push(json!({
            "path": ps(&m.path),
            "size": m.size,
            "presets": preset::preset_names(state, &m.path),
            "preset": preset::preset_name(state, &m.path),
        }));
    }
    let mut profiles = vec![];
    for (name, p) in &state.routers {
        profiles.push(json!({ "name": name, "models": p.models.len() }));
    }
    json!({ "models": found, "profiles": profiles })
}

/// `corral watch <pid>`, for the Corral of another computer that reached this one over ssh (see
/// `remote::link`): a hello with the server's API key, the server's whole log and then its new
/// lines, the GPUs every 2 s, and a last line when the server ends. Corral's own lines start
/// with \x1e, which no log line does. It ends when the server does, or when the other side goes
/// (a write fails).
fn watch(rest: &[String]) -> Result<ExitCode, Fail> {
    let [pid] = rest else {
        return Err(Fail::Usage(
            tr!("name the server's pid (corral status)", "indica il pid del server (corral status)").into(),
        ));
    };
    let pid: u32 = pid.parse().map_err(|_| Fail::Usage(trf!("not a pid: {pid}", "pid non valido: {pid}")))?;
    let Some(run) = server::running_now().into_iter().find(|r| r.pid == pid) else {
        return Err(trf!("no server running with pid {pid}", "nessun server attivo con pid {pid}").into());
    };
    let (tx, lines) = mpsc::channel();
    let (path, on) = (run.log.clone(), Arc::new(AtomicBool::new(true)));
    thread::spawn(move || server::tail(path, on, tx));
    let mut out = io::stdout().lock();
    // the key travels only through a pipe (the ssh of the Corral that asked), never to a screen
    let private = !out.is_terminal();
    let key = if private { run.api_key.clone() } else { String::new() };
    let state = state_as_saved(&BASE.join("state.json")).unwrap_or_default();
    let keys = if private { stored_keys(&state, &run) } else { None };
    // a failed write: the other side went away, nothing left to do
    let _ = stream_keys(&mut out, &run, &lines, &key, keys.as_deref());
    Ok(ExitCode::SUCCESS)
}

/// The API keys of the server of `run` as its preset or profile stores them (the general ones
/// and each client's, `preset::Keys`): the other computer's client configs need them. None: not
/// known (a preset not recorded, a profile gone).
pub(crate) fn stored_keys(state: &State, run: &RunFile) -> Option<String> {
    if run.info.router {
        return state.routers.get(&run.info.alias).map(|p| router::keys(p).value());
    }
    let model = Path::new(&run.info.model);
    let name = run.info.preset();
    let known = !name.is_empty() && preset::preset_names(state, model).iter().any(|n| n == name);
    known.then(|| preset::get_named(state, model, name).get("api_key").cloned().unwrap_or_default())
}

/// A line of the server's log as `watch` sends it. One that starts with \x1e would read as one of
/// Corral's own lines at the other end (a fake `end`, a fake `hello`), and a GGUF's metadata, which
/// llama-server prints in its log, can start a line with anything: the mark becomes a space.
pub(crate) fn as_log_line(line: &str) -> String {
    match line.strip_prefix('\u{1e}') {
        Some(rest) => format!(" {rest}"),
        None => line.to_string(),
    }
}

/// `stream_keys` without the stored keys (a host before they were sent).
#[cfg(test)]
pub(crate) fn stream(out: &mut impl Write, run: &RunFile, lines: &mpsc::Receiver<String>, key: &str) -> io::Result<()> {
    stream_keys(out, run, lines, key, None)
}

/// What `watch` sends, until the server ends or a write fails. The hello: `key`, the one the
/// server takes for Corral; `keys`, all of them as stored (see `stored_keys`; null: not known).
pub(crate) fn stream_keys(
    out: &mut impl Write,
    run: &RunFile,
    lines: &mpsc::Receiver<String>,
    key: &str,
    keys: Option<&str>,
) -> io::Result<()> {
    writeln!(out, "\u{1e}hello {}", json!({ "key": key, "keys": keys }))?;
    let mut last_gpus: Option<Instant> = None;
    loop {
        let alive = server::process_alive(run);
        if !alive {
            thread::sleep(Duration::from_millis(300)); // the tail reads the last lines
        }
        while let Ok(line) = lines.try_recv() {
            writeln!(out, "{}", as_log_line(&line))?;
        }
        if !alive {
            writeln!(out, "\u{1e}end")?;
            return out.flush();
        }
        if last_gpus.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
            let (gpus, vram) = gpu::gpus(run.pid);
            writeln!(out, "\u{1e}gpus {}", json!({ "gpus": gpus, "vram": vram }))?;
            last_gpus = Some(Instant::now());
        }
        out.flush()?;
        thread::sleep(Duration::from_millis(200));
    }
}

/// `corral rpc [--port N]`, for the Corral of another computer that reached this one over ssh
/// (see `remote::rpc_link`): the RPC server of the active llama.cpp on 127.0.0.1:N, which lends
/// this computer's GPUs to that one's llama-server. Only on the loopback: it asks no password,
/// the ssh tunnel is the way in. It lasts as long as the connection: a hello once it listens
/// (the devices lent, the llama.cpp build), the GPUs every 2 s, and when a write fails (the
/// other side went) the RPC server stops. Its output goes to logs/rpc-….log.
fn rpc(rest: &[String]) -> Result<ExitCode, Fail> {
    let words = split(rest, &["--port"], &[])?;
    let port: u16 = match words.values.get("--port") {
        Some(p) => p.parse().map_err(|_| Fail::Usage(trf!("not a port: {p}", "porta non valida: {p}")))?,
        None => remote::RPC_PORT,
    };
    let (state, _) = load_state();
    let inst = installs::active(&state).ok_or(tr!(
        "no llama.cpp install: add one from `corral`",
        "nessuna installazione di llama.cpp: aggiungine una da `corral`"
    ))?;
    let no_rpc = tr!(
        "this llama.cpp install has no RPC server: use a release, or build it again from Corral",
        "questa installazione di llama.cpp non ha il server RPC: usa una release, o ricompilala da Corral"
    );
    let bin = installs::rpc_server(&inst).ok_or(no_rpc)?;
    // the other side tries the next port when this one is taken, or claimed by another `corral rpc`
    let taken = || Fail::Error(format!("{}: {port}", remote::PORT_TAKEN));
    let Some(_claim) = PortClaim::take(port) else { return Err(taken()) };
    if preset::free_port("127.0.0.1", port) != Some(port) {
        return Err(taken());
    }
    let mut cmd = Command::new(&bin);
    cmd.args(["-H", "127.0.0.1", "-p", &port.to_string()]);
    // the weights sent once stay in the host's cache (~/.cache/llama.cpp/rpc): the next load is fast
    cmd.arg("-c");
    // its --help loads the backends, which print what kind of GPU each one is
    let help = capture(Command::new(&bin).arg("--help"), Duration::from_secs(30)).map(|o| o.stdout + &o.stderr);
    if let Some(dedicated) = installs::dedicated_gpus(&help.unwrap_or_default()) {
        cmd.args(["-d", &dedicated.join(",")]);
    }
    let _ = fs::create_dir_all(logs());
    let log_path = logs().join(format!("rpc-{}-{port}.log", file_stamp()));
    let mut log = File::create(&log_path).map_err(|e| format!("{}: {e}", log_path.display()))?;
    let (mut child, output) =
        spawn_merged(cmd).map_err(|e| trf!("can't start {}: {e}", "impossibile avviare {}: {e}", bin.display()))?;
    // its lines come a moment before it listens: ready once it takes a connection
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut devices = vec![];
    let mut last = String::new(); // its last line, for when it stops
    let t0 = Instant::now();
    loop {
        for line in output.try_iter() {
            let _ = writeln!(log, "{line}");
            if installs::device_line(&line).is_some() {
                devices.push(line.trim().to_string());
            }
            if !line.trim().is_empty() {
                last = line.trim().to_string();
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            // what it said last, once its output has ended
            while let Ok(line) = output.recv_timeout(Duration::from_millis(500)) {
                let _ = writeln!(log, "{line}");
                if !line.trim().is_empty() {
                    last = line.trim().to_string();
                }
            }
            // some other program took the port meanwhile: the next port, then
            if preset::free_port("127.0.0.1", port) != Some(port) {
                return Err(taken());
            }
            let code = exit_code(&status);
            return Err(trf!(
                "the RPC server stopped (code {code}): {last}",
                "il server RPC si è fermato (codice {code}): {last}"
            )
            .into());
        }
        if TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok() {
            break;
        }
        if t0.elapsed() > Duration::from_secs(60) {
            crate::common::stop(&Mutex::new(child), Duration::from_secs(3));
            return Err(tr!("the RPC server doesn't answer", "il server RPC non risponde").into());
        }
        thread::sleep(Duration::from_millis(100));
    }
    let hello = json!({ "version": installs::version(&inst), "backend": inst.backend, "devices": devices });
    let mut out = io::stdout().lock();
    // a failed write: the other side went away; either way the RPC server doesn't outlive it
    let _ = lend(&mut out, &mut child, &output, &mut log, &hello);
    crate::common::stop(&Mutex::new(child), Duration::from_secs(3));
    Ok(ExitCode::SUCCESS)
}

/// A port held for one `corral rpc`: two that start at the same moment both find it free, and
/// one RPC server would fail on it while the other's answer made it look ready. The claim is a
/// file only one of them can create (<data>/rpc/<port>.lock, with its pid), gone when it ends.
struct PortClaim(PathBuf);

impl PortClaim {
    fn take(port: u16) -> Option<Self> {
        let dir = BASE.join("rpc");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join(format!("{port}.lock"));
        // the claim of a `corral rpc` that was killed: the port is free again
        #[cfg(unix)]
        if let Ok(text) = fs::read_to_string(&path)
            && let Ok(pid) = text.trim().parse::<u32>()
            && !server::pid_alive(pid)
        {
            let _ = fs::remove_file(&path);
        }
        let mut file = OpenOptions::new().write(true).create_new(true).open(&path).ok()?;
        let _ = write!(file, "{}", std::process::id());
        Some(Self(path))
    }
}

impl Drop for PortClaim {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// What `rpc` sends while the RPC server runs: the hello, then the GPUs every 2 s (with the MiB
/// the RPC server holds). Ends when a write fails or the RPC server ends.
pub(crate) fn lend(
    out: &mut impl Write,
    child: &mut Child,
    output: &Receiver<String>,
    log: &mut File,
    hello: &Value,
) -> io::Result<()> {
    writeln!(out, "\u{1e}hello {hello}")?;
    loop {
        for line in output.try_iter() {
            let _ = writeln!(log, "{line}");
        }
        if let Ok(Some(_)) = child.try_wait() {
            writeln!(out, "\u{1e}end")?;
            return out.flush();
        }
        let (gpus, held) = gpu::gpus(child.id());
        writeln!(out, "\u{1e}gpus {}", json!({ "gpus": gpus, "vram": held }))?;
        out.flush()?;
        thread::sleep(Duration::from_secs(2));
    }
}

/// The servers `what` names, most precise first: the one with that pid (a pid wins even when it
/// is also another server's port), else those on that port, else the one with that name, else
/// those whose name contains it (ignoring case), else by its model's file: the whole name without
/// .gguf, or a part of it ("Q8_0"). When a test fits several, the next ones only narrow those down
/// (two copies of a model under one name: the quantization tells them apart). `stop` refuses a
/// `what` that still fits more than one.
fn named_servers<'a>(servers: &'a [RunFile], what: &str) -> Vec<&'a RunFile> {
    let port = |r: &RunFile| r.base.rsplit(':').next().unwrap_or_default().to_string();
    let lower = what.to_lowercase();
    // a router's "model" is a count of them, not a file
    let file = |r: &RunFile| (!r.info.router).then(|| fname(&r.info.model).to_lowercase());
    let stem = |r: &RunFile| file(r).map(|f| f.strip_suffix(".gguf").unwrap_or(&f).to_string());
    let tests: [&dyn Fn(&RunFile) -> bool; 6] = [
        &|r| r.pid.to_string() == what,
        &|r| port(r) == what,
        &|r| r.info.alias.to_lowercase() == lower,
        &|r| r.info.alias.to_lowercase().contains(&lower),
        &|r| stem(r).is_some_and(|s| s == lower),
        &|r| file(r).is_some_and(|f| f.contains(&lower)),
    ];
    let mut fits: Vec<&RunFile> = vec![];
    for test in tests {
        let pool: Vec<&RunFile> = if fits.is_empty() { servers.iter().collect() } else { fits.clone() };
        let found: Vec<&RunFile> = pool.into_iter().filter(|r| test(r)).collect();
        if found.len() == 1 {
            return found;
        }
        if !found.is_empty() {
            fits = found;
        }
    }
    fits
}

/// The one server `what` names (see `named_servers`), or `--pid N` (that pid only, for scripts).
fn one_server<'a>(servers: &'a [RunFile], words: &Words) -> Result<&'a RunFile, Fail> {
    let found = match (words.values.get("--pid"), &words.plain[..]) {
        (Some(pid), []) => {
            let pid: u32 = pid.parse().map_err(|_| Fail::Usage(trf!("not a pid: {pid}", "pid non valido: {pid}")))?;
            servers.iter().filter(|r| r.pid == pid).collect()
        }
        (None, [what]) => named_servers(servers, what),
        _ => {
            return Err(Fail::Usage(
                tr!(
                    "name the server (name, port or pid, or --pid N)",
                    "indica quale server (nome, porta o pid, o --pid N)"
                )
                .into(),
            ));
        }
    };
    let what = words.values.get("--pid").or(words.plain.first()).cloned().unwrap_or_default();
    match found[..] {
        [one] => Ok(one),
        [] => Err(trf!(
            "no server running «{what}» (corral status lists them)",
            "nessun server attivo «{what}» (corral status li elenca)"
        )
        .into()),
        _ => Err(trf!(
            "«{what}» matches {} servers: use the pid (corral status)",
            "«{what}» indica {} server: usa il pid (corral status)",
            found.len()
        )
        .into()),
    }
}

fn stop(rest: &[String]) -> Result<ExitCode, Fail> {
    let words = split(rest, &["--pid"], &["--all"])?;
    let servers = server::running_now();
    let chosen: Vec<&RunFile> = if words.flags.contains("--all") {
        if !words.plain.is_empty() || words.values.contains_key("--pid") {
            return Err(Fail::Usage(tr!("--all doesn't go with a name", "--all non va insieme a un nome").into()));
        }
        servers.iter().collect()
    } else {
        vec![one_server(&servers, &words)?]
    };
    if chosen.is_empty() {
        println!("{}", tr!("no servers running", "nessun server attivo"));
    }
    let mut code = ExitCode::SUCCESS;
    for r in chosen {
        if !stop_one(r) {
            code = ExitCode::FAILURE;
        }
    }
    Ok(code)
}

/// Stop one server, saying so: false when it's still running afterwards.
fn stop_one(r: &RunFile) -> bool {
    print!("{} ", trf!("stopping {} (pid {})…", "fermo {} (pid {})…", r.info.alias, r.pid));
    let _ = io::stdout().flush();
    let ended = server::stop_pid_checked(r.pid, Duration::from_secs(15));
    println!("{}", if ended { tr!("done", "fatto") } else { tr!("still running", "ancora attivo") });
    ended
}

// -- several models: ps, top, load, unload, restart, the Prometheus text -------------------------

/// A running server as `status` shows it: what it answered.
#[derive(Clone, Debug, Default)]
pub(crate) struct Live {
    /// ok, loading, error, no-answer (as `status --json` says it)
    pub health: &'static str,
    /// a router's models (GET /models)
    pub models: Vec<router::Status>,
}

/// GET `path` from a local server (2 s at most).
fn api_get(base: &str, key: &str, path: &str) -> Option<ureq::Response> {
    let r = HTTP.get(&format!("{base}{path}")).timeout(Duration::from_secs(2));
    let r = if key.is_empty() { r } else { r.set("Authorization", &format!("Bearer {key}")) };
    r.call().ok()
}

/// The health word of `status --json` for what `server::health_of` says.
fn health_word(h: &str) -> &'static str {
    match h {
        "ok" => "ok",
        "caricamento" => "loading",
        "errore" => "error",
        _ => "no-answer",
    }
}

/// Ask every server in `servers` its health and, a router, its models.
fn sample(servers: &[RunFile]) -> Vec<Live> {
    let mut out = vec![];
    for r in servers {
        let health = health_word(server::health_of(&r.base, &r.api_key));
        let mut live = Live { health, ..Live::default() };
        if health == "ok" && r.info.router {
            let models = api_get(&r.base, &r.api_key, "/models").and_then(|resp| resp.into_json::<Value>().ok());
            live.models = models.map(|v| router::parse_models(&v)).unwrap_or_default();
        }
        out.push(live);
    }
    out
}

/// A router model's state in words.
fn model_state(m: &router::Status) -> String {
    if m.failed {
        let code = m.exit.map_or(String::new(), |c| format!(" {c}"));
        return trf!("failed (code{code})", "fallito (codice{code})");
    }
    match m.state.as_str() {
        "loaded" => tr!("loaded", "caricato").into(),
        "loading" => tr!("loading", "in caricamento").into(),
        "unloaded" => tr!("not loaded", "non caricato").into(),
        "sleeping" => tr!("sleeping", "sospeso").into(),
        "downloading" => tr!("downloading", "in download").into(),
        other => other.into(),
    }
}

/// A server's health in words.
fn health_text(h: &str) -> &'static str {
    match h {
        "ok" => tr!("ready", "pronto"),
        "loading" => tr!("loading", "caricamento"),
        "error" => tr!("error", "errore"),
        _ => tr!("no answer", "non risponde"),
    }
}

fn models_json_of(models: &[router::Status]) -> Vec<Value> {
    let bytes = |m: &router::Status| m.memory.as_ref().and_then(|x| x.effective.as_ref()).map(|u| u.bytes());
    models
        .iter()
        .map(|m| json!({ "id": m.id, "state": m.state, "failed": m.failed, "exit_code": m.exit, "memory_bytes": bytes(m) }))
        .collect()
}

/// The fleet of the servers running here, asked once each (`ps`, `top`, `status --prom`): the
/// items keyed by pid, so two probes match.
fn fleet_now() -> Fleet {
    let (state, _) = load_state();
    fleet::probe(&server::running_now(), &state)
}

/// What isn't known: never shown as 0.
fn na() -> String {
    tr!("n/a", "n/d").into()
}

/// "40s", "7m", "2h05" for a number of seconds.
fn ago(s: u64) -> String {
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        _ => format!("{}h{:02}", s / 3600, s % 3600 / 60),
    }
}

/// A row's name: a router's model under its router.
fn item_name(i: &Item) -> String {
    match i.kind {
        Kind::Model => format!("  · {}", i.name),
        Kind::Router => format!("{} (router)", i.name),
        Kind::Server => i.name.clone(),
    }
}

/// The bytes an item holds on the GPUs (`gpu`) or in RAM: "—" none there, n/a not known.
fn mem_text(i: &Item, gpu: bool) -> String {
    let there: Vec<&fleet::Mem> = i.memory.iter().filter(|m| (m.dev != Dev::Ram) == gpu).collect();
    if there.is_empty() {
        return "—".into();
    }
    there.iter().filter_map(|m| m.bytes).reduce(|a, b| a + b).map_or_else(na, size)
}

/// Where an item's memory figures come from, in a word.
fn source_text(i: &Item) -> String {
    let known = i.memory.iter().find(|m| m.bytes.is_some()).or(i.memory.first());
    match known.map(|m| m.source) {
        None => String::new(),
        Some(MemSource::Measured) => "llama.cpp".into(),
        Some(MemSource::Process) => tr!("process", "processo").into(),
        Some(MemSource::Estimated) => tr!("estimated", "stimata").into(),
        Some(MemSource::Unknown) => na(),
    }
}

/// Generation tokens/s: now, else the last minutes' average, else llama-server's own average.
fn gen_rate(i: &Item) -> Option<f64> {
    let own = match (i.tokens_out, i.gen_secs) {
        (Some(n), Some(s)) if s > 0.0 => Some(n as f64 / s),
        _ => None,
    };
    i.gen_tps.now.or(i.gen_tps.avg).or(own)
}

/// `corral ps`: the fleet's tree (each router with its models under it), what each holds and
/// where the figure comes from, then this computer's GPUs and RAM.
pub(crate) fn ps_table(f: &Fleet) -> String {
    let head = if crate::lang::italian() {
        ["PID", "NOME", "STATO", "VRAM", "RAM", "MEMORIA DA", "CONTESTO", "SLOT", "CODA", "TOK/S", "DA"]
    } else {
        ["PID", "NAME", "STATE", "VRAM", "RAM", "MEMORY FROM", "CONTEXT", "SLOTS", "QUEUE", "TOK/S", "UP"]
    };
    let [pid, name, state, vram, ram, from, ctx, slots, queue, tps, up] = head;
    let mut out = format!(
        "{pid:<8} {name:<28} {state:<18} {vram:>9} {ram:>9} {from:<11} {ctx:>13} {slots:>5} {queue:>5} {tps:>6} {up}\n"
    );
    for i in &f.items {
        let pid =
            if i.kind == Kind::Model { String::new() } else { i.pids.first().map(u32::to_string).unwrap_or_default() };
        // what only a model that holds memory has: blank for one that isn't loaded
        let holds = i.state.holds_memory();
        let when = |s: String| if holds { s } else { String::new() };
        let (vram, ram) = (when(mem_text(i, true)), when(mem_text(i, false)));
        let source = when(source_text(i));
        let own = i.kind != Kind::Router; // a router's own process has no slots of its own
        let ctx = match (&i.ctx[..], own) {
            (_, false) => String::new(),
            ([], _) => when(na()),
            (c, _) => format!("{}/{}", c.iter().map(|c| c.used).sum::<u64>(), c.iter().map(|c| c.total).sum::<u64>()),
        };
        let slots = if own { when(i.slots.map_or_else(na, |(b, t)| format!("{b}/{t}"))) } else { String::new() };
        let queue = when(i.queue.map_or_else(na, |q| q.to_string()));
        let tps = when(gen_rate(i).map_or_else(na, |t| format!("{t:.1}")));
        let up = i.uptime_s.map(ago).unwrap_or_default();
        out += &format!(
            "{pid:<8} {:<28} {:<18} {vram:>9} {ram:>9} {source:<11} {ctx:>13} {slots:>5} {queue:>5} {tps:>6} {up}\n",
            clip(&item_name(i), 28),
            clip(&i.state.label(), 18),
        );
    }
    let gib = |mib: Option<u64>| mib.map_or_else(na, |m| size(m << 20));
    for d in &f.devices {
        match d.dev {
            Some(Dev::Gpu(n)) => {
                out += &trf!(
                    "GPU {n} {}: {} used of {} · {} free\n",
                    "GPU {n} {}: {} in uso su {} · {} libera\n",
                    d.name,
                    gib(d.used_mib),
                    gib(d.total_mib),
                    gib(d.free_mib)
                )
            }
            Some(Dev::Ram) if d.free_mib.is_some() => {
                out += &trf!("RAM: {} available\n", "RAM: {} disponibile\n", gib(d.free_mib))
            }
            _ => {}
        }
    }
    out
}

fn list_running(rest: &[String]) -> Result<ExitCode, Fail> {
    let words = split(rest, &[], &["--json"])?;
    if let Some(extra) = words.plain.first() {
        return Err(Fail::Usage(trf!("one word too many: {extra}", "parola in più: {extra}")));
    }
    let f = fleet_now();
    if words.flags.contains("--json") {
        println!("{}", serde_json::to_string_pretty(&f.json()).unwrap_or_default());
    } else if f.items.is_empty() {
        println!("{}", tr!("no servers running", "nessun server attivo"));
    } else {
        print!("{}", ps_table(&f));
    }
    Ok(ExitCode::SUCCESS)
}

/// One line of `top`: an item of the fleet.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TopLine {
    /// the item's key: the same in the next probe
    pub key: String,
    pub name: String,
    pub state: String,
    /// requests running, waiting
    pub requests: Option<(u64, u64)>,
    /// tokens generated so far, and the seconds spent generating them (None: not known)
    pub generated: Option<(u64, Option<f64>)>,
}

pub(crate) fn top_lines(f: &Fleet) -> Vec<TopLine> {
    f.items
        .iter()
        .map(|i| TopLine {
            key: i.key.clone(),
            name: item_name(i),
            state: i.state.label(),
            requests: match (i.processing, i.queue) {
                (None, None) => None,
                (run, wait) => Some((run.unwrap_or(0), wait.unwrap_or(0))),
            },
            generated: i.tokens_out.map(|n| (n, i.gen_secs)),
        })
        .collect()
}

/// `corral top`'s table: tok/s now from the tokens generated since `before` (`secs` earlier),
/// the average from llama-server's own count. n/a where the server doesn't say (no --metrics).
pub(crate) fn top_table(lines: &[TopLine], before: &[TopLine], secs: f64) -> String {
    let head = if crate::lang::italian() {
        ["NOME", "STATO", "IN CORSO+CODA", "T/S ORA", "T/S MEDIA", "GENERATI"]
    } else {
        ["NAME", "STATE", "ACTIVE+QUEUED", "T/S NOW", "T/S AVG", "GENERATED"]
    };
    let [name, state, requests, now, avg, generated] = head;
    let mut out = format!("{name:<30} {state:<18} {requests:>13} {now:>9} {avg:>9} {generated:>10}\n");
    for l in lines {
        let req =
            l.requests.map_or_else(na, |(run, wait)| if wait > 0 { format!("{run}+{wait}") } else { run.to_string() });
        let previous = before.iter().find(|b| b.key == l.key).and_then(|b| b.generated);
        let rate = match (l.generated, previous) {
            (Some((n, _)), Some((m, _))) if secs > 0.0 => format!("{:.1}", n.saturating_sub(m) as f64 / secs),
            _ => na(),
        };
        let average = match l.generated {
            Some((n, Some(s))) if s > 0.0 => format!("{:.1}", n as f64 / s),
            _ => na(),
        };
        let total = l.generated.map_or_else(na, |(n, _)| n.to_string());
        out += &format!(
            "{:<30} {:<18} {req:>13} {rate:>9} {average:>9} {total:>10}\n",
            clip(&l.name, 30),
            clip(&l.state, 18)
        );
    }
    out
}

const TOP_EVERY: Duration = Duration::from_secs(2);

/// `corral top [--once]`: the table every 2 s, until Ctrl+C. Plain text, no full-screen
/// interface: it works over ssh and in a pipe (where each table follows the last one).
fn top(rest: &[String]) -> Result<ExitCode, Fail> {
    let words = split(rest, &[], &["--once"])?;
    if let Some(extra) = words.plain.first() {
        return Err(Fail::Usage(trf!("one word too many: {extra}", "parola in più: {extra}")));
    }
    let once = words.flags.contains("--once");
    let screen = io::stdout().is_terminal() && !once;
    let mut before: Vec<TopLine> = vec![];
    let mut then = Instant::now();
    // --once: two looks a second apart, so tok/s "now" means something
    let mut looks = 0;
    loop {
        let lines = top_lines(&fleet_now());
        let secs = then.elapsed().as_secs_f64();
        then = Instant::now();
        looks += 1;
        if once && looks == 1 {
            before = lines;
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        if screen {
            // the table stays at the top (crossterm: also a Windows console without escape codes)
            use ratatui::crossterm::{cursor::MoveTo, execute, terminal::Clear, terminal::ClearType};
            let _ = execute!(io::stdout(), MoveTo(0, 0), Clear(ClearType::All));
        }
        let mut out = format!("corral top · {} · {}\n", clock(), tr!("Ctrl+C exits", "Ctrl+C esce"));
        if lines.is_empty() {
            out += tr!("no servers running\n", "nessun server attivo\n");
        } else {
            out += &top_table(&lines, &before, secs);
        }
        if !screen && !once {
            out.push('\n'); // in a pipe each table follows the last one
        }
        // not print!: it panics once the pipe has closed (head, less…)
        let mut stdout = io::stdout();
        if write!(stdout, "{out}").and_then(|()| stdout.flush()).is_err() || once {
            return Ok(ExitCode::SUCCESS);
        }
        before = lines;
        thread::sleep(TOP_EVERY);
    }
}

/// `corral load|unload <profile|router> <model-id>`: through the running router of that profile.
fn load_unload(rest: &[String], load: bool) -> Result<ExitCode, Fail> {
    let words = split(rest, &[], &[])?;
    let [which, id] = &words.plain[..] else {
        return Err(Fail::Usage(
            tr!(
                "name the profile (or its router's port or pid) and the model's id",
                "indica il profilo (o porta o pid del suo router) e l'id del modello"
            )
            .into(),
        ));
    };
    let routers: Vec<RunFile> = server::running_now().into_iter().filter(|r| r.info.router).collect();
    let r = match named_servers(&routers, which)[..] {
        [one] => one,
        [] => {
            return Err(trf!(
                "no multi-model profile running «{which}» (corral ps lists them)",
                "nessun profilo multi-modello attivo «{which}» (corral ps li elenca)"
            )
            .into());
        }
        ref many => {
            return Err(trf!(
                "«{which}» matches {} routers: use the pid (corral ps)",
                "«{which}» indica {} router: usa il pid (corral ps)",
                many.len()
            )
            .into());
        }
    };
    let models = api_get(&r.base, &r.api_key, "/models").and_then(|resp| resp.into_json::<Value>().ok());
    let models = models.map(|v| router::parse_models(&v)).unwrap_or_default();
    // not an id: the model's file, as the profile names it (e.g. "Q8_0")
    let (state, _) = load_state();
    let entries = state.routers.get(&r.info.alias).map(|p| p.models.clone()).unwrap_or_default();
    let id = &model_id(id, &entries)?;
    if !models.is_empty() && !models.iter().any(|m| &m.id == id) {
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        return Err(trf!(
            "{} has no model «{id}» (models: {})",
            "{} non ha un modello «{id}» (modelli: {})",
            r.info.alias,
            ids.join(", ")
        )
        .into());
    }
    // unloaded on purpose: the Corral in charge of the router doesn't load it again for a pin
    // (and doesn't call it an eviction) until it's loaded again (see `server::holds`)
    if !load {
        server::set_hold(r.pid, id, true);
    }
    let done = if load { router::load(&r.base, &r.api_key, id) } else { router::unload(&r.base, &r.api_key, id) };
    if done.is_err() && !load {
        server::set_hold(r.pid, id, false);
    }
    done.map_err(|e| format!("{}: {e}", r.info.alias))?;
    if load {
        server::set_hold(r.pid, id, false);
    }
    let msg = if load {
        trf!(
            "{id}: loading on {} (corral ps shows when it's loaded)",
            "{id}: in caricamento su {} (corral ps mostra quando è caricato)",
            r.info.alias
        )
    } else {
        trf!("{id}: unloaded from {}", "{id}: scaricato da {}", r.info.alias)
    };
    println!("{msg}");
    Ok(ExitCode::SUCCESS)
}

/// The id of the profile's model `what` names: an id as it is; else the model whose file is
/// called so (without .gguf), else whose file's name contains it (ignoring case). Several: an
/// error naming them; none: `what` as it was (the router may know it).
fn model_id(what: &str, entries: &[router::Entry]) -> Result<String, String> {
    if entries.iter().any(|e| e.id == what) {
        return Ok(what.into());
    }
    let lower = what.to_lowercase();
    let file = |e: &router::Entry| fname(&e.model).to_lowercase();
    let tests: [&dyn Fn(&router::Entry) -> bool; 2] =
        [&|e| file(e).strip_suffix(".gguf") == Some(lower.as_str()), &|e| file(e).contains(&lower)];
    for test in tests {
        match entries.iter().filter(|e| test(e)).collect::<Vec<_>>()[..] {
            [] => {}
            [one] => return Ok(one.id.clone()),
            ref many => {
                let ids: Vec<&str> = many.iter().map(|e| e.id.as_str()).collect();
                return Err(trf!(
                    "«{what}» matches the files of {}: use the id",
                    "«{what}» corrisponde ai file di {}: usa l'id",
                    ids.join(", ")
                ));
            }
        }
    }
    Ok(what.into())
}

/// How a running server was started, to start it again: its profile (a router), or its model
/// with the preset its run file names (`server::name_preset`); a run file that names none (an
/// older Corral's, a draft never saved) the preset whose alias it has, the one in use first.
fn restart_target(state: &State, r: &RunFile) -> Result<Target, String> {
    if r.info.router {
        if state.routers.contains_key(&r.info.alias) {
            return Ok(Target::Profile(r.info.alias.clone()));
        }
        return Err(trf!(
            "no profile «{}» any more: start it again from `corral`",
            "il profilo «{}» non c'è più: riavvialo da `corral`",
            r.info.alias
        ));
    }
    let path = PathBuf::from(&r.info.model);
    if !path.is_file() {
        return Err(trf!("{}: the model is gone", "{}: il modello non c'è più", r.info.model));
    }
    let names = preset::preset_names(state, &path);
    let recorded = r.info.preset();
    if names.iter().any(|n| n == recorded) {
        return Ok(Target::Model { path, preset: Some(recorded.to_string()) });
    }
    let current = preset::preset_name(state, &path);
    let same_alias = |name: &String| preset::get_named(state, &path, name).get("alias") == Some(&r.info.alias);
    let name = if same_alias(&current) { Some(current) } else { names.into_iter().find(same_alias) };
    Ok(Target::Model { path, preset: name })
}

/// `corral restart <name|port|pid>`: stop it, then start it again the way `corral start` does.
fn restart(rest: &[String]) -> Result<ExitCode, Fail> {
    let words = split(rest, &["--pid"], &[])?;
    let servers = server::running_now();
    let r = one_server(&servers, &words)?;
    let (state, _) = load_state();
    let target = restart_target(&state, r)?;
    if r.foreground && r.owner != 0 && same_process(r.owner, r.owner_mark) {
        // stopped here, its service would see a stop asked for (not restarted) and the server
        // started again here would run outside it
        return Err(trf!(
            "{} runs under `corral start --foreground` (pid {}), a service's way: restart the service instead ({}), \
             or stop it with `corral stop`",
            "{} gira sotto `corral start --foreground` (pid {}), come fa un servizio: riavvia il servizio ({}), \
             o fermalo con `corral stop`",
            r.info.alias,
            r.owner,
            service_restart_hint(&service_name(&target.name()), r.pid)
        )
        .into());
    }
    if !stop_one(r) {
        return Err(tr!("it didn't stop: not started again", "non si è fermato: non lo riavvio").into());
    }
    // the same port again: wait until the old process lets it go (else the start moves it)
    if let Some((host, port)) = r.base.rsplit_once("://").map(|(_, a)| a).and_then(|a| a.rsplit_once(':'))
        && let Ok(port) = port.parse::<u16>()
    {
        let host = if host == "localhost" { "127.0.0.1" } else { host };
        let t0 = Instant::now();
        while preset::free_port(host, port) != Some(port) && t0.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(200));
        }
    }
    start(&target.start_words())
}

/// The command that restarts service `name` (see `install_service`); `pid`: its server's.
fn service_restart_hint(name: &str, pid: u32) -> String {
    if cfg!(target_os = "macos") {
        format!("launchctl kickstart -k gui/$(id -u)/{name}")
    } else if cfg!(windows) {
        format!("corral stop --pid {pid} && schtasks /Run /TN Corral\\{name}")
    } else {
        format!("systemctl --user restart {name}")
    }
}

/// A Prometheus label value: \ " and line breaks escaped.
fn label(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

/// This computer's name, for the `host` label (`localhost` when it can't be read).
fn this_host() -> String {
    let from_env = ["COMPUTERNAME", "HOSTNAME"].iter().find_map(|k| env::var(k).ok());
    let from_file = || ["/proc/sys/kernel/hostname", "/etc/hostname"].iter().find_map(|p| fs::read_to_string(p).ok());
    let from_cmd = || capture(&mut Command::new("hostname"), Duration::from_secs(2)).ok().map(|o| o.stdout);
    let name = from_env.or_else(from_file).or_else(from_cmd).unwrap_or_default();
    let name = name.trim();
    if name.is_empty() { "localhost".into() } else { name.to_string() }
}

/// The word serde gives a value (a `State`'s tag, a `MemSource`, a `Dev`).
fn word_of(v: Value) -> String {
    match v {
        Value::String(s) => s,
        Value::Object(o) => match o.get("state") {
            Some(Value::String(s)) => s.clone(),
            _ => o.keys().next().cloned().unwrap_or_default(),
        },
        _ => String::new(),
    }
}

/// `corral status --prom`: the fleet here in the Prometheus text format, for a scraper
/// (node_exporter's textfile collector, or a script behind a web server). Per model the labels
/// server (the server or router), model, host (`here` for this computer); only what is known.
pub(crate) fn prom_text(f: &Fleet, here: &str) -> String {
    let mut out = String::new();
    let mut family = |name: &str, kind: &str, help: &str, samples: Vec<(String, f64)>| {
        // the servers' family says what it is even with nothing in it
        if samples.is_empty() && name != "corral_server_up" {
            return;
        }
        out += &format!("# HELP {name} {help}\n# TYPE {name} {kind}\n");
        for (labels, v) in samples {
            out += &format!("{name}{{{labels}}} {v}\n");
        }
    };
    let host = |i: &Item| label(if i.host.is_empty() { here } else { &i.host });
    let server_name = |i: &Item| match &i.parent {
        Some(p) => f.get(p).map_or_else(String::new, |r| r.name.clone()),
        None => i.name.clone(),
    };
    let model_of = |i: &Item| if i.kind == Kind::Router { String::new() } else { i.model_id.clone() };
    // the server's pid (its key in a probe): two servers may have the same name (the same preset
    // started twice), and a series must be one
    let pid = |i: &Item| {
        let server = i.parent.as_deref().and_then(|p| f.get(p)).unwrap_or(i);
        server.pids.first().map_or_else(|| server.key.clone(), u32::to_string)
    };
    let labels = |i: &Item| {
        format!(
            "server=\"{}\",pid=\"{}\",model=\"{}\",host=\"{}\"",
            label(&server_name(i)),
            label(&pid(i)),
            label(&model_of(i)),
            host(i)
        )
    };
    let servers: Vec<&Item> = f.items.iter().filter(|i| i.kind != Kind::Model).collect();
    // a router's own row sums its models up: the models' figures alone, not counted twice
    let models: Vec<&Item> = f.items.iter().filter(|i| i.kind != Kind::Router).collect();
    family(
        "corral_server_up",
        "gauge",
        "1 when the server (or router) answers its health check as ready.",
        servers
            .iter()
            .map(|i| {
                let (name, pid, router) = (label(&i.name), label(&pid(i)), i.kind == Kind::Router);
                let l = format!("server=\"{name}\",pid=\"{pid}\",host=\"{}\",router=\"{router}\"", host(i));
                (l, f64::from(i.state == fleet::State::Ready))
            })
            .collect(),
    );
    family(
        "corral_server_start_time_seconds",
        "gauge",
        "When the server started (unix time).",
        servers
            .iter()
            .filter_map(|i| {
                let l = format!("server=\"{}\",pid=\"{}\",host=\"{}\"", label(&i.name), label(&pid(i)), host(i));
                Some((l, f.at.saturating_sub(i.uptime_s?) as f64))
            })
            .collect(),
    );
    family(
        "corral_model_state",
        "gauge",
        "A model's state (the label: ready, loading, sleeping, unloaded, failed…), always 1.",
        models.iter().map(|i| (format!("{},state=\"{}\"", labels(i), label(&word_of(json!(i.state)))), 1.0)).collect(),
    );
    let ctx_sum = |i: &Item, used: bool| {
        (!i.ctx.is_empty()).then(|| i.ctx.iter().map(|c| if used { c.used } else { c.total }).sum::<u64>() as f64)
    };
    type Figure = fn(&Item) -> Option<f64>;
    let figures: [(&str, &str, &str, Figure); 10] = [
        ("corral_requests_processing", "gauge", "Requests being processed.", |i| i.processing.map(|v| v as f64)),
        ("corral_requests_deferred", "gauge", "Requests waiting for a free slot.", |i| i.queue.map(|v| v as f64)),
        ("corral_requests_total", "counter", "Requests answered (from the log).", |i| i.requests.map(|v| v as f64)),
        ("corral_prompt_tokens_total", "counter", "Prompt tokens processed.", |i| i.tokens_in.map(|v| v as f64)),
        ("corral_tokens_predicted_total", "counter", "Tokens generated.", |i| i.tokens_out.map(|v| v as f64)),
        ("corral_tokens_predicted_seconds_total", "counter", "Seconds spent generating tokens.", |i| i.gen_secs),
        ("corral_slots_busy", "gauge", "Slots processing a request.", |i| i.slots.map(|(b, _)| b as f64)),
        ("corral_slots", "gauge", "Slots (parallel requests).", |i| i.slots.map(|(_, t)| t as f64)),
        ("corral_generation_tokens_per_second", "gauge", "Generation speed now, tokens/s.", |i| i.gen_tps.now),
        ("corral_prompt_tokens_per_second", "gauge", "Prompt processing speed of the last request, tokens/s.", |i| {
            i.prompt_tps.now
        }),
    ];
    for (name, kind, help, figure) in figures {
        family(name, kind, help, models.iter().filter_map(|i| Some((labels(i), figure(i)?))).collect());
    }
    for (name, help, used) in [
        ("corral_context_used_tokens", "Tokens in the slots' context, all slots together.", true),
        ("corral_context_size_tokens", "The slots' context size, all slots together.", false),
    ] {
        family(name, "gauge", help, models.iter().filter_map(|i| Some((labels(i), ctx_sum(i, used)?))).collect());
    }
    let mut memory = vec![];
    for i in &f.items {
        for m in &i.memory {
            let Some(bytes) = m.bytes else { continue };
            let dev = match m.dev {
                Dev::Gpu(n) => format!("gpu{n}"),
                Dev::Gpus => "gpus".into(),
                Dev::Ram => "ram".into(),
            };
            let source = word_of(json!(m.source));
            memory.push((format!("{},device=\"{dev}\",source=\"{source}\"", labels(i)), bytes as f64));
        }
    }
    family(
        "corral_memory_bytes",
        "gauge",
        "Memory held, per device (gpuN, gpus, ram) and where the figure comes from (measured by llama.cpp, \
         process from the driver/OS, estimated). A router's own process has model=\"\".",
        memory,
    );
    let gpus: Vec<&fleet::Device> = f.devices.iter().filter(|d| matches!(d.dev, Some(Dev::Gpu(_)))).collect();
    let gpu_labels = |d: &fleet::Device| {
        let n = match d.dev {
            Some(Dev::Gpu(n)) => n,
            _ => 0,
        };
        format!("host=\"{}\",gpu=\"{n}\",name=\"{}\"", label(here), label(&d.name))
    };
    for (name, help, mib) in [
        (
            "corral_gpu_memory_used_bytes",
            "A GPU's memory in use (all programs).",
            (|d| d.used_mib) as fn(&fleet::Device) -> Option<u64>,
        ),
        ("corral_gpu_memory_total_bytes", "A GPU's memory.", |d| d.total_mib),
    ] {
        family(
            name,
            "gauge",
            help,
            gpus.iter().filter_map(|d| Some((gpu_labels(d), (mib(d)? << 20) as f64))).collect(),
        );
    }
    let ram = f.devices.iter().filter(|d| d.dev == Some(Dev::Ram)).filter_map(|d| d.free_mib);
    family(
        "corral_ram_available_bytes",
        "gauge",
        "RAM available on this computer.",
        ram.map(|mib| (format!("host=\"{}\"", label(here)), (mib << 20) as f64)).collect(),
    );
    out
}

// -- services ---------------------------------------------------------------------------------

fn service(rest: &[String]) -> Result<ExitCode, Fail> {
    let Some((action, rest)) = rest.split_first() else {
        return Err(Fail::Usage(tr!("say install, list or remove", "indica install, list o remove").into()));
    };
    match action.as_str() {
        "install" => {
            let words = split(rest, &["--preset", "--profile"], &[])?;
            let (state, _) = load_state();
            let target = target(&state, &words)?;
            let exe = env::current_exe()
                .map_err(|e| trf!("can't find the corral program: {e}", "non trovo il programma corral: {e}"))?;
            let mut cmd = vec![ps(&exe), "start".into()];
            cmd.extend(target.start_words());
            cmd.push("--foreground".into());
            install_service(&service_name(&target.name()), &target.describe(), &cmd)?;
        }
        "list" => list_services()?,
        "remove" => {
            let [name] = rest else {
                return Err(Fail::Usage(
                    tr!(
                        "name the service to remove (corral service list)",
                        "indica il servizio da togliere (corral service list)"
                    )
                    .into(),
                ));
            };
            // "corral-x" as listed, or the name it was made from
            let name = name.trim_end_matches(".service").trim_end_matches(".plist").trim_end_matches(".cmd");
            let name = if name.starts_with("corral-") { name.to_string() } else { service_name(name) };
            remove_service(&name)?;
        }
        _ => return Err(Fail::Usage(trf!("unknown action: {action}", "azione sconosciuta: {action}"))),
    }
    Ok(ExitCode::SUCCESS)
}

/// corral-<name>, in the characters every service manager accepts.
fn service_name(name: &str) -> String {
    let clean: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    format!("corral-{}", clean.trim_matches('-'))
}

/// The names (without `ext`) of Corral's service files in `dir`, sorted.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn service_files(dir: &Path, ext: &str) -> Vec<String> {
    let mut names = vec![];
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = e.file_name().to_string_lossy().into_owned();
        if let Some(name) = file.strip_suffix(ext)
            && name.starts_with("corral-")
        {
            names.push(name.to_string());
        }
    }
    names.sort();
    names
}

/// A word for a systemd unit: in double quotes, with \ and " escaped, % doubled (it starts a
/// specifier) and, for ExecStart= (`exec`), $ doubled too (it would expand a variable).
#[cfg(any(target_os = "linux", test))]
fn systemd_word(s: &str, exec: bool) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' if exec => out.push_str("$$"),
            '\n' | '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The systemd user unit that runs `cmd` (corral start … --foreground) with the data in `home`.
#[cfg(any(target_os = "linux", test))]
pub fn systemd_unit(description: &str, cmd: &[String], home: &Path) -> String {
    let exec: Vec<String> = cmd.iter().map(|w| systemd_word(w, true)).collect();
    let home_var = systemd_word(&format!("CORRAL_HOME={}", ps(home)), false);
    let description = description.replace('%', "%%").replace(['\n', '\r'], " ");
    let lines = [
        tr!(
            "# written by `corral service install`; `corral service remove` removes it",
            "# scritto da `corral service install`; si toglie con `corral service remove`"
        )
        .to_string(),
        "[Unit]".into(),
        format!("Description=Corral: {description}"),
        String::new(),
        "[Service]".into(),
        format!("Environment={home_var}"),
        format!("ExecStart={}", exec.join(" ")),
        tr!(
            "# an exit with a code other than 0 (a crash) restarts it after 5 s; `systemctl stop` doesn't",
            "# un'uscita con codice diverso da 0 (un crash) lo riavvia dopo 5 s; `systemctl stop` no"
        )
        .into(),
        "Restart=on-failure".into(),
        "RestartSec=5".into(),
        tr!(
            "# SIGTERM to Corral only, which stops llama-server the graceful way",
            "# SIGTERM solo a Corral, che ferma llama-server nel modo ordinato"
        )
        .into(),
        "KillMode=mixed".into(),
        "TimeoutStopSec=20".into(),
        String::new(),
        "[Install]".into(),
        "WantedBy=default.target".into(),
    ];
    lines.join("\n") + "\n"
}

/// The launchd agent that runs `cmd` at login with the data in `home` and its messages in `log`.
#[cfg(any(target_os = "macos", test))]
pub fn launchd_plist(label: &str, cmd: &[String], home: &Path, log: &Path) -> String {
    let xml = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let mut lines = vec![
        r#"<?xml version="1.0" encoding="UTF-8"?>"#.to_string(),
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#
            .into(),
        r#"<plist version="1.0">"#.into(),
        "<dict>".into(),
        format!("  <key>Label</key><string>{}</string>", xml(label)),
        "  <key>ProgramArguments</key>".into(),
        "  <array>".into(),
    ];
    for word in cmd {
        lines.push(format!("    <string>{}</string>", xml(word)));
    }
    lines.extend([
        "  </array>".into(),
        format!(
            "  <key>EnvironmentVariables</key><dict><key>CORRAL_HOME</key><string>{}</string></dict>",
            xml(&ps(home))
        ),
        "  <key>RunAtLoad</key><true/>".into(),
        tr!(
            "  <!-- an exit with a code other than 0 (a crash) restarts it -->",
            "  <!-- un'uscita con codice diverso da 0 (un crash) lo riavvia -->"
        )
        .into(),
        "  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>".into(),
        format!("  <key>StandardOutPath</key><string>{}</string>", xml(&ps(log))),
        format!("  <key>StandardErrorPath</key><string>{}</string>", xml(&ps(log))),
        "</dict>".into(),
        "</plist>".into(),
    ]);
    lines.join("\n") + "\n"
}

// systemd (Linux)

#[cfg(target_os = "linux")]
fn unit_dir() -> PathBuf {
    let xdg = env::var_os("XDG_CONFIG_HOME").filter(|_| !cfg!(test)); // tests: their own home
    let config = xdg.map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    config.join("systemd").join("user")
}

#[cfg(target_os = "linux")]
fn systemctl(args: &[&str]) -> Result<String, String> {
    if cfg!(test) {
        return Ok(String::new()); // the tests never touch the user's services
    }
    let out = capture(Command::new("systemctl").arg("--user").args(args), Duration::from_secs(60))
        .map_err(|e| format!("systemctl: {e}"))?;
    if out.ok { Ok(out.stdout) } else { Err(format!("systemctl --user {}: {}", args.join(" "), out.stderr.trim())) }
}

/// systemd keeps the user's services up without a login session ("linger").
#[cfg(target_os = "linux")]
fn lingering() -> bool {
    if cfg!(test) {
        return false;
    }
    let user = env::var("USER").unwrap_or_default();
    let query = ["show-user", &user, "--property=Linger", "--value"];
    let out = capture(Command::new("loginctl").args(query), Duration::from_secs(10));
    out.is_ok_and(|o| o.stdout.trim() == "yes")
}

#[cfg(target_os = "linux")]
fn install_service(name: &str, description: &str, cmd: &[String]) -> Result<(), String> {
    let dir = unit_dir();
    let file = dir.join(format!("{name}.service"));
    let err = |e: std::io::Error| format!("{}: {e}", file.display());
    fs::create_dir_all(&dir).map_err(err)?;
    fs::write(&file, systemd_unit(description, cmd, &BASE)).map_err(err)?;
    println!("{} {}", tr!("written", "scritto"), file.display());
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", &format!("{name}.service")])?;
    println!(
        "{}",
        tr!(
            "active: it starts when you log in, and again if it crashes",
            "attivo: parte quando accedi e riparte se cade"
        )
    );
    let logs = logs().display().to_string();
    println!(
        "{}",
        trf!(
            "messages: journalctl --user -u {name} · the server's log in {logs}",
            "messaggi: journalctl --user -u {name} · log del server in {logs}"
        )
    );
    if !lingering() {
        println!(
            "{}",
            tr!(
                "to start it with the computer, even with nobody logged in (e.g. a machine used over SSH):",
                "per farlo partire con il computer, anche senza accesso (es. una macchina usata via SSH):"
            )
        );
        println!("  loginctl enable-linger");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn list_services() -> Result<(), String> {
    let names = service_files(&unit_dir(), ".service");
    if names.is_empty() {
        println!("{}", tr!("no Corral services", "nessun servizio di Corral"));
    }
    for name in names {
        // `is-active` exits 3 when the service is stopped: the answer is on stdout either way
        let query = ["--user", "is-active", &format!("{name}.service")];
        let state = capture(Command::new("systemctl").args(query), Duration::from_secs(10)).map(|o| o.stdout);
        println!("{name:<32} {}", state.unwrap_or_default().trim());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn remove_service(name: &str) -> Result<(), String> {
    let file = unit_dir().join(format!("{name}.service"));
    if !file.exists() {
        return Err(trf!("no service {name} ({} isn't there)", "nessun servizio {name} ({} non c'è)", file.display()));
    }
    let _ = systemctl(&["disable", "--now", &format!("{name}.service")]); // also stops its server
    fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    systemctl(&["daemon-reload"])?;
    println!("{}", trf!("removed {name}", "tolto {name}"));
    Ok(())
}

// launchd (macOS)

#[cfg(target_os = "macos")]
fn agents_dir() -> PathBuf {
    home().join("Library").join("LaunchAgents")
}

/// The user's launchd domain, gui/<uid>.
#[cfg(target_os = "macos")]
fn gui_domain() -> String {
    format!("gui/{}", unsafe { libc::getuid() })
}

#[cfg(target_os = "macos")]
fn launchctl(args: &[&str]) -> Result<(), String> {
    if cfg!(test) {
        return Ok(()); // the tests never touch the user's services
    }
    let out = capture(Command::new("launchctl").args(args), Duration::from_secs(60))
        .map_err(|e| format!("launchctl: {e}"))?;
    if out.ok { Ok(()) } else { Err(format!("launchctl {}: {}", args.join(" "), out.stderr.trim())) }
}

#[cfg(target_os = "macos")]
fn install_service(name: &str, _description: &str, cmd: &[String]) -> Result<(), String> {
    let dir = agents_dir();
    let file = dir.join(format!("{name}.plist"));
    let log = logs().join(format!("{name}.log"));
    let err = |e: std::io::Error| format!("{}: {e}", file.display());
    fs::create_dir_all(&dir).map_err(err)?;
    fs::create_dir_all(logs()).map_err(err)?;
    if file.exists() {
        let _ = launchctl(&["bootout", &format!("{}/{name}", gui_domain())]); // the old version goes
    }
    fs::write(&file, launchd_plist(name, cmd, &BASE, &log)).map_err(err)?;
    println!("{} {}", tr!("written", "scritto"), file.display());
    launchctl(&["bootstrap", &gui_domain(), &ps(&file)])?;
    let log = log.display().to_string();
    println!(
        "{}",
        trf!(
            "active: it starts when you log in, and again if it crashes · messages in {log}",
            "attivo: parte quando accedi e riparte se cade · messaggi in {log}"
        )
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn list_services() -> Result<(), String> {
    let names = service_files(&agents_dir(), ".plist");
    if names.is_empty() {
        println!("{}", tr!("no Corral services", "nessun servizio di Corral"));
    }
    for name in names {
        println!("{name}");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn remove_service(name: &str) -> Result<(), String> {
    let file = agents_dir().join(format!("{name}.plist"));
    if !file.exists() {
        return Err(trf!("no service {name} ({} isn't there)", "nessun servizio {name} ({} non c'è)", file.display()));
    }
    let _ = launchctl(&["bootout", &format!("{}/{name}", gui_domain())]); // also stops its server
    fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    println!("{}", trf!("removed {name}", "tolto {name}"));
    Ok(())
}

// the Task Scheduler (Windows). Older kinds, still found, replaced and removed: a task that ran a
// script (services/NAME.cmd) through conhost --headless and cmd.exe (Windows Defender flagged it as
// Behavior:Win32/Persistence), and before it (0.6) a script in the Startup folder.

/// A text for the task's XML.
#[cfg(any(windows, test))]
fn xml_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// A word on a Windows command line as programs split it (Corral, through Rust's std, among them):
/// as it is when it has no space; else in double quotes, the backslashes before the closing quote
/// doubled. None: a word with a " (no service needs one).
#[cfg(any(windows, test))]
fn win_word(s: &str) -> Option<String> {
    if s.contains('"') {
        return None;
    }
    if !s.is_empty() && !s.contains([' ', '\t']) {
        return Some(s.into());
    }
    let trailing = s.len() - s.trim_end_matches('\\').len();
    Some(format!("\"{s}{}\"", "\\".repeat(trailing)))
}

/// What a service's task runs: `exe` (corral.exe) itself, with the data folder first (`--home`:
/// a task can't set CORRAL_HOME) and then `words` (start … --foreground --service NAME). None: a
/// word with a ". The Task Scheduler expands %VARIABLES% in it, as in any task.
#[cfg(any(windows, test))]
pub fn task_arguments(home: &Path, words: &[String]) -> Option<String> {
    let all = ["--home".to_string(), ps(home)].into_iter().chain(words.iter().cloned());
    Some(all.map(|w| win_word(&w)).collect::<Option<Vec<_>>>()?.join(" "))
}

/// The Task Scheduler's task (its XML) that runs `exe` with `arguments` in `workdir` when `user`
/// logs in, with no time limit, on battery too, at normal priority, restarted 3 times a minute
/// apart if it can't start (a crash of the server: `service_loop`).
#[cfg(any(windows, test))]
pub fn task_xml(description: &str, exe: &str, arguments: &str, workdir: &Path, user: &str) -> String {
    let user = xml_text(user);
    let lines = [
        r#"<?xml version="1.0" encoding="UTF-16"?>"#.to_string(),
        r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">"#.into(),
        "  <RegistrationInfo>".into(),
        format!("    <Description>Corral: {}</Description>", xml_text(description)),
        "  </RegistrationInfo>".into(),
        "  <Triggers>".into(),
        "    <LogonTrigger>".into(),
        "      <Enabled>true</Enabled>".into(),
        format!("      <UserId>{user}</UserId>"),
        "    </LogonTrigger>".into(),
        "  </Triggers>".into(),
        "  <Principals>".into(),
        r#"    <Principal id="Author">"#.into(),
        format!("      <UserId>{user}</UserId>"),
        "      <LogonType>InteractiveToken</LogonType>".into(),
        "      <RunLevel>LeastPrivilege</RunLevel>".into(),
        "    </Principal>".into(),
        "  </Principals>".into(),
        "  <Settings>".into(),
        "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>".into(),
        "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>".into(),
        "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>".into(),
        "    <StartWhenAvailable>true</StartWhenAvailable>".into(),
        "    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>".into(),
        "    <Priority>5</Priority>".into(),
        "    <RestartOnFailure>".into(),
        "      <Interval>PT1M</Interval>".into(),
        "      <Count>3</Count>".into(),
        "    </RestartOnFailure>".into(),
        "  </Settings>".into(),
        r#"  <Actions Context="Author">"#.into(),
        "    <Exec>".into(),
        format!("      <Command>{}</Command>", xml_text(exe)),
        format!("      <Arguments>{}</Arguments>", xml_text(arguments)),
        format!("      <WorkingDirectory>{}</WorkingDirectory>", xml_text(&ps(workdir))),
        "    </Exec>".into(),
        "  </Actions>".into(),
        "</Task>".into(),
    ];
    lines.join("\r\n") + "\r\n"
}

/// The kinds of Corral services Windows may hold.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum WinService {
    /// a task that runs corral.exe (`task_xml`)
    Task,
    /// an older task that ran services/NAME.cmd through cmd.exe (and conhost --headless)
    ScriptTask,
    /// 0.6: a script in the Startup folder
    #[cfg_attr(not(windows), allow(dead_code))] // found by the Windows code only
    Startup,
}

/// The kind of a task, from its XML (as `schtasks /Query /XML` gives it, or Corral's copy): one
/// whose action is cmd.exe or conhost.exe is the older kind. None: not a Corral service's.
#[cfg(any(windows, test))]
fn task_kind(xml: &str) -> Option<WinService> {
    let tag = |t: &str| {
        let from = xml.find(&format!("<{t}>"))? + t.len() + 2;
        let to = from + xml[from..].find(&format!("</{t}>"))?;
        Some(xml[from..to].to_lowercase())
    };
    let (command, arguments) = (tag("Command")?, tag("Arguments").unwrap_or_default());
    if ["cmd.exe", "conhost.exe"].iter().any(|p| command.ends_with(p)) && arguments.contains(".cmd") {
        return Some(WinService::ScriptTask);
    }
    arguments.split_whitespace().any(|w| w == "--service").then_some(WinService::Task)
}

/// An older Corral's service script (the task's, or the Startup folder's): its first lines say
/// `corral service install` wrote it, and it runs `… "start" …`. Another program's file by the
/// same name is left alone.
#[cfg(any(windows, test))]
fn is_service_script(text: &str) -> bool {
    text.contains("corral service install") && text.contains("\"start\"")
}

/// UTF-16 text (with its byte order mark) as schtasks reads and writes it.
#[cfg(any(windows, test))]
fn utf16(text: &str) -> Vec<u8> {
    [0xFEFFu16].into_iter().chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect()
}

#[cfg(any(windows, test))]
fn from_utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
    String::from_utf16_lossy(units.strip_prefix(&[0xFEFF]).unwrap_or(&units))
}

/// The task's name in the Task Scheduler: in a folder of Corral's own.
#[cfg(windows)]
fn task_name(name: &str) -> String {
    format!(r"Corral\{name}")
}

/// Where Corral keeps a copy of each task it registered (NAME.xml: how `list` finds them), and
/// where the older kind's scripts were (NAME.cmd).
#[cfg(windows)]
fn task_dir() -> PathBuf {
    BASE.join("services")
}

#[cfg(windows)]
fn schtasks(args: &[&str]) -> Result<String, String> {
    if cfg!(test) {
        return Ok(String::new()); // the tests never touch the user's services
    }
    let out =
        capture(Command::new("schtasks").args(args), Duration::from_secs(60)).map_err(|e| format!("schtasks: {e}"))?;
    if out.ok { Ok(out.stdout) } else { Err(format!("schtasks {}: {}", args.join(" "), out.stderr.trim())) }
}

/// The Startup folder, where 0.6 put its services (a script that didn't restart).
#[cfg(windows)]
fn startup_dir() -> PathBuf {
    if cfg!(test) {
        return home().join("Startup"); // the tests never touch the user's services
    }
    let appdata = env::var_os("APPDATA").map(PathBuf::from);
    let appdata = appdata.unwrap_or_else(|| home().join("AppData").join("Roaming"));
    appdata.join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Startup")
}

/// Service `name`'s kinds found here, each with its file: the task (by Corral's copy of its XML,
/// or the task itself as the Task Scheduler has it), the older task's script, the Startup script.
#[cfg(windows)]
fn service_kinds(name: &str) -> Vec<(WinService, PathBuf)> {
    let read = |p: &Path| fs::read_to_string(p).unwrap_or_default();
    let mut out = vec![];
    let copy = task_dir().join(format!("{name}.xml"));
    let script = task_dir().join(format!("{name}.cmd"));
    let registered = schtasks(&["/Query", "/TN", &task_name(name), "/XML", "ONE"]).unwrap_or_default();
    let kind = task_kind(&registered).or_else(|| fs::read(&copy).ok().and_then(|b| task_kind(&from_utf16(&b))));
    match kind {
        Some(WinService::ScriptTask) => out.push((WinService::ScriptTask, script.clone())),
        Some(k) => out.push((k, copy)),
        None => {}
    }
    if script.is_file() && is_service_script(&read(&script)) && kind != Some(WinService::ScriptTask) {
        out.push((WinService::ScriptTask, script));
    }
    let startup = startup_dir().join(format!("{name}.cmd"));
    if startup.is_file() && is_service_script(&read(&startup)) {
        out.push((WinService::Startup, startup));
    }
    out
}

/// Stop a service's corral.exe and its server: the server by its stop marker first (the service
/// then ends with success, not tried again), what is left of the task's processes after (an older
/// task's cmd.exe with its tree), then the task. A Startup script's server: `corral stop`.
#[cfg(windows)]
fn stop_task(name: &str) {
    if !cfg!(test) {
        // its processes, by their command line: `--service NAME` (this kind), `NAME.cmd` (cmd.exe,
        // the older kind); names are [a-z0-9-]
        let find = format!(
            "Get-CimInstance Win32_Process | Where-Object {{ $w = @($_.CommandLine -split '\\s+' | \
             ForEach-Object {{ $_.Trim('\"') }}); ($w -contains '--service' -and $w -contains '{name}') -or \
             ($_.Name -eq 'cmd.exe' -and $w -contains '{name}.cmd') }} | ForEach-Object {{ $_.ProcessId }}"
        );
        let mut query = Command::new("powershell");
        query.args(["-NoProfile", "-NonInteractive", "-Command", &find]);
        let out = capture(&mut query, Duration::from_secs(60)).map(|o| o.stdout).unwrap_or_default();
        let pids: Vec<u32> = out.lines().filter_map(|l| l.trim().parse().ok()).collect();
        for r in server::running_now().iter().filter(|r| pids.contains(&r.owner)) {
            let _ = server::stop_pid_checked(r.pid, Duration::from_secs(10));
        }
        for pid in pids.iter().filter(|p| pid_alive(**p)) {
            let _ =
                capture(Command::new("taskkill").args(["/F", "/T", "/PID", &pid.to_string()]), Duration::from_secs(30));
        }
    }
    let _ = schtasks(&["/End", "/TN", &task_name(name)]);
}

#[cfg(windows)]
fn install_service(name: &str, description: &str, cmd: &[String]) -> Result<(), String> {
    let mut words = cmd[1..].to_vec();
    words.extend(["--service".to_string(), name.to_string()]);
    let Some(arguments) = task_arguments(&BASE, &words) else {
        return Err(tr!(
            "a name with \" can't go in a service: rename the preset or the model",
            "un nome con \" non può stare in un servizio: rinomina il preset o il modello"
        )
        .into());
    };
    let user = match (env::var("USERDOMAIN"), env::var("USERNAME")) {
        (Ok(domain), Ok(user)) if !domain.is_empty() => format!(r"{domain}\{user}"),
        (_, Ok(user)) => user,
        _ => return Err(tr!("who is the user? USERNAME isn't set", "chi è l'utente? USERNAME non c'è").into()),
    };
    let old = service_kinds(name);
    if !old.is_empty() {
        stop_task(name); // installed again: the running one goes first
    }
    let xml = task_xml(description, &cmd[0], &arguments, &BASE, &user);
    let dir = task_dir();
    let copy = dir.join(format!("{name}.xml"));
    let err = |e: io::Error| format!("{}: {e}", copy.display());
    fs::create_dir_all(&dir).map_err(err)?;
    // schtasks reads the XML as UTF-16, as the Task Scheduler writes it; the copy stays (see `task_dir`)
    fs::write(&copy, utf16(&xml)).map_err(err)?;
    let task = task_name(name);
    // /F: an older task of the same name is replaced
    if let Err(e) = schtasks(&["/Create", "/TN", &task, "/XML", &ps(&copy), "/F"]) {
        let _ = fs::remove_file(&copy);
        return Err(e);
    }
    // the older kinds' scripts go: the task took their place
    for (kind, file) in old {
        if kind != WinService::Task && fs::remove_file(&file).is_ok() {
            println!("{} {}", tr!("removed the old", "tolto il vecchio"), file.display());
        }
    }
    schtasks(&["/Run", "/TN", &task])?; // started now too, as on the other systems
    let logs = logs().display().to_string();
    println!(
        "{}",
        trf!(
            "active: a Task Scheduler task ({task}) starts corral.exe when you log in (a console window may \
             flash), and again if the server crashes (3 times, a minute apart) · the server's log in {logs}, \
             the service's in {logs}\\service-{name}.log",
            "attivo: un'attività dell'Utilità di pianificazione ({task}) avvia corral.exe quando accedi (una \
             finestra può comparire per un attimo), e lo riavvia se il server cade (3 volte, a un minuto l'una \
             dall'altra) · log del server in {logs}, del servizio in {logs}\\service-{name}.log"
        )
    );
    println!(
        "{}",
        tr!(
            "note: Windows Defender may flag an unsigned corral.exe that starts itself at logon; if it does, \
             use a signed release (or build your own), or remove the service (corral service remove)",
            "nota: Windows Defender può segnalare un corral.exe non firmato che si avvia da solo all'accesso; \
             se succede, usa una release firmata (o compilala tu), o togli il servizio (corral service remove)"
        )
    );
    Ok(())
}

/// The state the Task Scheduler gives a task (in the system's language), "" = not known.
#[cfg(windows)]
fn task_state(name: &str) -> String {
    let out = schtasks(&["/Query", "/TN", &task_name(name), "/FO", "CSV", "/NH"]).unwrap_or_default();
    let last = out.lines().next().and_then(|l| l.rsplit(',').next()).unwrap_or("");
    last.trim().trim_matches('"').to_string()
}

#[cfg(windows)]
fn list_services() -> Result<(), String> {
    let mut names = service_files(&task_dir(), ".xml");
    names.extend(service_files(&task_dir(), ".cmd"));
    names.extend(service_files(&startup_dir(), ".cmd"));
    names.sort();
    names.dedup();
    let mut any = false;
    for name in names {
        for (kind, _) in service_kinds(&name) {
            any = true;
            let what = match kind {
                WinService::Task => task_state(&name),
                WinService::ScriptTask => tr!(
                    "older kind, a task running a script: `corral service install` again replaces it",
                    "vecchio tipo, un'attività che esegue uno script: un nuovo `corral service install` lo sostituisce"
                )
                .into(),
                WinService::Startup => tr!(
                    "Startup folder (0.6): `corral service install` again moves it to the Task Scheduler",
                    "cartella Esecuzione automatica (0.6): un nuovo `corral service install` lo sposta \
                     nell'Utilità di pianificazione"
                )
                .into(),
            };
            println!("{name:<32} {what}");
        }
    }
    if !any {
        println!("{}", tr!("no Corral services", "nessun servizio di Corral"));
    }
    Ok(())
}

#[cfg(windows)]
fn remove_service(name: &str) -> Result<(), String> {
    let kinds = service_kinds(name);
    if kinds.is_empty() {
        return Err(trf!(
            "no service {name} (corral service list shows them)",
            "nessun servizio {name} (corral service list li elenca)"
        ));
    }
    if kinds.iter().any(|(k, _)| *k != WinService::Startup) {
        stop_task(name);
        schtasks(&["/Delete", "/TN", &task_name(name), "/F"])?;
    }
    for (kind, file) in &kinds {
        fs::remove_file(file).map_err(|e| format!("{}: {e}", file.display()))?;
        if *kind == WinService::Startup {
            println!(
                "{}",
                tr!(
                    "a server the old Startup script started keeps running until you close its window (or corral stop)",
                    "un server avviato dal vecchio script di Esecuzione automatica resta attivo finché non chiudi la \
                     sua finestra (o corral stop)"
                )
            );
        }
    }
    let left = service_files(&task_dir(), ".xml").len() + service_files(&task_dir(), ".cmd").len();
    if left == 0 && !cfg!(test) {
        // the last one: Corral's folder in the Task Scheduler goes too (schtasks can't do it)
        let rmdir =
            "$s = New-Object -ComObject Schedule.Service; $s.Connect(); $s.GetFolder('\\').DeleteFolder('Corral', 0)";
        let _ = capture(
            Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", rmdir]),
            Duration::from_secs(30),
        );
    }
    println!("{}", trf!("removed {name}", "tolto {name}"));
    Ok(())
}

// elsewhere

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn install_service(_name: &str, _description: &str, cmd: &[String]) -> Result<(), String> {
    let quoted: Vec<String> =
        cmd.iter().map(|w| if w.contains(' ') { format!("\"{w}\"") } else { w.clone() }).collect();
    Err(trf!(
        "not on this system yet: make a task that runs at login, with CORRAL_HOME={}:\n  {}",
        "su questo sistema non c'è ancora: crea un'attività che all'accesso esegua, con CORRAL_HOME={}:\n  {}",
        BASE.display(),
        quoted.join(" ")
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn list_services() -> Result<(), String> {
    Err(tr!("no services on this system yet", "su questo sistema i servizi non ci sono ancora").into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn remove_service(_name: &str) -> Result<(), String> {
    Err(tr!("no services on this system yet", "su questo sistema i servizi non ci sono ancora").into())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn command_words() {
        let w = split(&words("qwen --preset lungo --foreground"), &["--preset", "--profile"], &["--foreground"]);
        let w = w.ok().unwrap();
        assert_eq!((w.plain, w.values["--preset"].as_str()), (vec!["qwen".to_string()], "lungo"));
        assert!(w.flags.contains("--foreground"));
        assert!(matches!(split(&words("--bogus"), &[], &[]), Err(Fail::Usage(_))));
        assert!(matches!(split(&words("--preset"), &["--preset"], &[]), Err(Fail::Usage(_))));
        assert!(since(unix_now()).ends_with('s'));
        assert_eq!(since(unix_now() - 7_500), "2h05");
    }

    #[test]
    fn service_files_are_quoted() {
        assert_eq!(service_name("Qwen3-8B (veloce)"), "corral-qwen3-8b--veloce");
        let cmd = words("/opt/corral start /m/qwen.gguf --preset 100% --foreground");
        let mut cmd = cmd;
        cmd[2] = "/m/my model $HOME.gguf".into(); // a space and a $ in a path
        let unit = systemd_unit("qwen \"100%\"", &cmd, Path::new("/dati/corral"));
        assert!(unit.contains("Description=Corral: qwen \"100%%\"\n"));
        assert!(unit.contains("Environment=\"CORRAL_HOME=/dati/corral\"\n"));
        assert!(unit.contains(
            "ExecStart=\"/opt/corral\" \"start\" \"/m/my model $$HOME.gguf\" \"--preset\" \"100%%\" \"--foreground\"\n"
        ));
        assert!(unit.contains("Restart=on-failure") && unit.contains("KillMode=mixed"));
        let plist =
            launchd_plist("corral-a&b", &words("/opt/corral start <x>"), Path::new("/d"), Path::new("/d/a.log"));
        assert!(plist.contains("<string>corral-a&amp;b</string>") && plist.contains("<string>&lt;x&gt;</string>"));
        assert!(plist.contains("<key>SuccessfulExit</key><false/>"));

        // Windows: the task's words as corral.exe splits them, the data folder first
        let mut cmd = words("start x --preset 100% --foreground --service corral-x");
        cmd[1] = r"C:\Modelli & co\qwen.gguf".into();
        let args = task_arguments(Path::new(r"C:\Dati è\"), &cmd).unwrap();
        assert_eq!(
            args,
            r#"--home "C:\Dati è\\" start "C:\Modelli & co\qwen.gguf" --preset 100% --foreground --service corral-x"#
        );
        assert_eq!(win_word(""), Some("\"\"".into()));
        cmd[1] = "a\"b".into();
        assert_eq!(task_arguments(Path::new("C:\\"), &cmd), None);
    }

    /// The task runs corral.exe itself: no conhost, no cmd.exe, no script.
    #[test]
    fn task_scheduler_xml() {
        let exe = r"C:\Program Files\Corral\corral.exe";
        let words = words("start qwen --foreground --service corral-qwen");
        let args = task_arguments(Path::new(r"C:\Users\me\.corral"), &words).unwrap();
        let xml = task_xml("qwen <fast> & co", exe, &args, Path::new(r"C:\Users\me\.corral"), r"PC\me");
        let expected = [
            r#"<?xml version="1.0" encoding="UTF-16"?>"#,
            r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">"#,
            "  <RegistrationInfo>",
            "    <Description>Corral: qwen &lt;fast&gt; &amp; co</Description>",
            "  </RegistrationInfo>",
            "  <Triggers>",
            "    <LogonTrigger>",
            "      <Enabled>true</Enabled>",
            r"      <UserId>PC\me</UserId>",
            "    </LogonTrigger>",
            "  </Triggers>",
            "  <Principals>",
            r#"    <Principal id="Author">"#,
            r"      <UserId>PC\me</UserId>",
            "      <LogonType>InteractiveToken</LogonType>",
            "      <RunLevel>LeastPrivilege</RunLevel>",
            "    </Principal>",
            "  </Principals>",
            "  <Settings>",
            "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
            "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
            "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>",
            "    <StartWhenAvailable>true</StartWhenAvailable>",
            "    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
            "    <Priority>5</Priority>",
            "    <RestartOnFailure>",
            "      <Interval>PT1M</Interval>",
            "      <Count>3</Count>",
            "    </RestartOnFailure>",
            "  </Settings>",
            r#"  <Actions Context="Author">"#,
            "    <Exec>",
            r"      <Command>C:\Program Files\Corral\corral.exe</Command>",
            r"      <Arguments>--home C:\Users\me\.corral start qwen --foreground --service corral-qwen</Arguments>",
            r"      <WorkingDirectory>C:\Users\me\.corral</WorkingDirectory>",
            "    </Exec>",
            "  </Actions>",
            "</Task>",
        ];
        assert_eq!(xml, expected.join("\r\n") + "\r\n");
        let lower = xml.to_lowercase();
        assert!(!lower.contains("conhost") && !lower.contains("cmd.exe") && !lower.contains(".cmd"));
        assert_eq!(task_kind(&xml), Some(WinService::Task));
        assert_eq!(from_utf16(&utf16(&xml)), xml, "the copy reads back");
    }

    /// The older kinds, recognised by their text: the task that ran a script through conhost and
    /// cmd.exe (as schtasks /Query /XML gives it), its script, 0.6's Startup script.
    #[test]
    fn older_windows_services_by_their_text() {
        let old_task = "<Task><Actions Context=\"Author\"><Exec>\r\n\
             <Command>%SystemRoot%\\System32\\conhost.exe</Command>\r\n\
             <Arguments>--headless %SystemRoot%\\System32\\cmd.exe /d /c corral-qwen.cmd</Arguments>\r\n\
             <WorkingDirectory>C:\\Users\\me\\.corral\\services</WorkingDirectory></Exec></Actions></Task>";
        assert_eq!(task_kind(old_task), Some(WinService::ScriptTask));
        let windowed = old_task.replace(r"%SystemRoot%\System32\conhost.exe", r"%SystemRoot%\System32\cmd.exe");
        assert_eq!(
            task_kind(&windowed.replace("--headless %SystemRoot%\\System32\\cmd.exe ", "")),
            Some(WinService::ScriptTask)
        );
        assert_eq!(task_kind("<Task><Exec><Command>C:\\other.exe</Command></Exec></Task>"), None, "not Corral's");
        assert_eq!(task_kind(""), None);
        let task_script = "@echo off\r\nrem written by `corral service install`, run by the Task Scheduler; \
             `corral service remove` removes it\r\nchcp 65001 > nul\r\nset \"CORRAL_HOME=C:\\d\"\r\nset tries=0\r\n\
             :again\r\n\"C:\\corral.exe\" \"start\" \"C:\\m\\q.gguf\" \"--foreground\"\r\n";
        let startup_script = "@echo off\r\nrem scritto da `corral service install`; si toglie con `corral service \
             remove`\r\nchcp 65001 > nul\r\nif not \"%~1\"==\"min\" start \"Corral: q\" /min \"%~f0\" min & exit /b\r\n\
             set \"CORRAL_HOME=C:\\d\"\r\n\"C:\\corral.exe\" \"start\" \"C:\\m\\q.gguf\" \"--foreground\"\r\n";
        assert!(is_service_script(task_script) && is_service_script(startup_script));
        assert!(!is_service_script("@echo off\r\nstart notepad\r\n"), "another program's");
    }

    /// The loop a Windows service's corral.exe runs (its task's script did it before): a stop
    /// asked for ends it at once; a crash or a failed start is tried again 3 times, then it fails.
    #[test]
    fn a_service_tries_again_after_a_crash_not_after_a_stop() {
        let mut tries = 0;
        let stopped = service_loop(
            || {
                tries += 1;
                Ok(ExitCode::SUCCESS)
            },
            Duration::ZERO,
        );
        assert_eq!((stopped.ok(), tries), (Some(ExitCode::SUCCESS), 1), "a stop asked for: not again");
        let mut tries = 0;
        let crashed = service_loop(
            || {
                tries += 1;
                if tries % 2 == 0 { Err(Fail::Error("no install".into())) } else { Ok(ExitCode::FAILURE) }
            },
            Duration::ZERO,
        );
        assert_eq!((crashed.ok(), tries), (Some(ExitCode::FAILURE), 1 + SERVICE_RETRIES));
        let mut tries = 0;
        let back = service_loop(
            || {
                tries += 1;
                Ok(if tries < 3 { ExitCode::FAILURE } else { ExitCode::SUCCESS })
            },
            Duration::ZERO,
        );
        assert_eq!((back.ok(), tries), (Some(ExitCode::SUCCESS), 3), "up again, then stopped");
        let mut tries = 0;
        let usage = service_loop(
            || {
                tries += 1;
                Err(Fail::Usage("?".into()))
            },
            Duration::ZERO,
        );
        assert!(matches!(usage, Err(Fail::Usage(_))) && tries == 1, "wrong words: not again");
        assert_eq!(SERVICE_RETRY_WAIT, Duration::ZERO, "the tests don't wait a minute");
    }

    /// A run file as `server::running_now` reads it.
    fn run_file(pid: u32, alias: &str, port: u16, router: bool) -> RunFile {
        serde_json::from_value(json!({
            "pid": pid, "base": format!("http://127.0.0.1:{port}"), "api_key": "", "log": "x.log",
            "started": unix_now() - 125, "keep": true,
            "info": { "alias": alias, "model": "/m/qwen.gguf", "mmproj": "", "endpoint": "", "install": "",
                      "backend": "", "version": "", "settings": [], "router": router },
        }))
        .unwrap()
    }

    #[test]
    fn which_server_a_word_names() {
        // the pid of one is the port of another, and part of a third's name
        let servers = [
            run_file(8080, "qwen", 8081, false),
            run_file(4242, "gemma", 8080, false),
            run_file(77, "x8080", 9000, false),
            run_file(78, "qwen-coder", 9001, false),
        ];
        let pids = |what: &str| named_servers(&servers, what).iter().map(|r| r.pid).collect::<Vec<_>>();
        assert_eq!(pids("8080"), [8080]); // the pid wins over the port and the name
        assert_eq!(pids("8081"), [8080]); // a port
        assert_eq!(pids("QWEN"), [8080]); // the whole name wins over a part of another's
        assert_eq!(pids("coder"), [78]);
        assert_eq!(pids("en"), [8080, 78]); // a part of two names: `stop` refuses it
        assert!(pids("nessuno").is_empty());
        // two copies of a model under one name, and a name that doesn't fit: the model's file
        let file = |pid: u32, alias: &str, model: &str| RunFile {
            info: crate::dashboard::Info { alias: alias.into(), model: model.into(), ..Default::default() },
            ..run_file(pid, alias, 9100 + pid as u16, false)
        };
        let copies = [
            file(1, "qwen", "/m/Qwen3-8B-Q4_K_M.gguf"),
            file(2, "qwen", "/m/Qwen3-8B-Q8_0.gguf"),
            file(3, "chat", "/m/Gemma-3-4b-Q8_0.gguf"),
        ];
        let pids = |what: &str| named_servers(&copies, what).iter().map(|r| r.pid).collect::<Vec<_>>();
        assert_eq!(pids("qwen"), [1, 2], "still two: refused");
        assert_eq!(pids("Qwen3-8B-Q8_0"), [2], "the file's name");
        assert_eq!(pids("gemma"), [3], "a part of it");
        assert_eq!(pids("Q8_0"), [2, 3], "two files: refused");
        assert_eq!(pids("q4_k_m"), [1]);
        // a profile's model by its file, for `corral load` / `unload`
        let entry = |id: &str, model: &str| router::Entry { id: id.into(), model: model.into(), ..Default::default() };
        let entries =
            [entry("a", "/m/SmolLM2-Q4_K_M.gguf"), entry("b", "/m/SmolLM2-Q8_0.gguf"), entry("c", "/m/q8.gguf")];
        assert_eq!(model_id("b", &entries).as_deref(), Ok("b"));
        assert_eq!(model_id("q8_0", &entries).as_deref(), Ok("b"));
        assert_eq!(model_id("SmolLM2-Q4_K_M", &entries).as_deref(), Ok("a"));
        assert_eq!(model_id("Q8", &entries).as_deref(), Ok("c"), "the whole name before a part of another's");
        assert!(model_id("smollm2", &entries).is_err_and(|e| e.contains("a, b")));
        assert_eq!(model_id("zeta", &entries).as_deref(), Ok("zeta"));
        // --pid: that pid only, never a port or a name
        let w = |s: &str| split(&words(s), &["--pid"], &["--all"]).ok().unwrap();
        assert_eq!(one_server(&servers, &w("--pid 8080")).ok().map(|r| r.pid), Some(8080));
        assert!(matches!(one_server(&servers, &w("--pid 9000")), Err(Fail::Error(_))));
        assert!(matches!(one_server(&servers, &w("--pid nove")), Err(Fail::Usage(_))));
        assert!(matches!(one_server(&servers, &w("--pid 77 x8080")), Err(Fail::Usage(_))));
        assert!(matches!(one_server(&servers, &w("en")), Err(Fail::Error(e)) if e.contains("indica 2 server")));
        assert!(matches!(one_server(&servers, &w("")), Err(Fail::Usage(_))));
    }

    #[test]
    fn new_commands_words() {
        let usage = Some(ExitCode::from(2));
        let run_words = |s: &str| run(&words(s));
        for wrong in [
            "ps di-troppo",
            "ps --bogus",
            "top di-troppo",
            "top --bogus",
            "load",
            "load solo-uno",
            "unload a b c",
            "restart",
            "restart --pid",
            "stop --pid nove",
            "stop --all --pid 3",
            "status --json --prom",
        ] {
            assert_eq!(run_words(wrong), usage, "{wrong}");
        }
        // nothing by that name runs here (the tests' servers are called otherwise)
        assert_eq!(run_words("load nessun-router-cosi m"), Some(ExitCode::FAILURE));
        assert_eq!(run_words("restart nessun-server-cosi"), Some(ExitCode::FAILURE));
        assert_eq!(run_words("stop --pid 4000000000"), Some(ExitCode::FAILURE));
    }

    /// Windows: the task's copy in the data folder (schtasks left alone in the tests) runs corral.exe
    /// directly; installing again replaces an older task's script and a 0.6 Startup script of the
    /// same service; `list` and `remove` know all three kinds; another program's file is left alone.
    #[cfg(windows)]
    #[test]
    fn windows_services() {
        let dir = std::env::temp_dir().join(format!("corral-service-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let model = dir.join("Servizio-Q4_K_M.gguf");
        fs::write(&model, "gguf").unwrap();
        fs::create_dir_all(startup_dir()).unwrap();
        fs::create_dir_all(task_dir()).unwrap();
        let script =
            "rem written by `corral service install`\r\n\"C:\\corral.exe\" \"start\" \"x\" \"--foreground\"\r\n";
        let startup = startup_dir().join("corral-servizio.cmd");
        let old_task = task_dir().join("corral-servizio.cmd");
        fs::write(&startup, script).unwrap();
        fs::write(&old_task, script).unwrap();
        let ok = Some(ExitCode::SUCCESS);
        let names = |kinds: Vec<(WinService, PathBuf)>| kinds.into_iter().map(|k| k.0).collect::<Vec<_>>();
        assert_eq!(names(service_kinds("corral-servizio")), [WinService::ScriptTask, WinService::Startup]);
        assert_eq!(run(&["service".into(), "list".into()]), ok);
        assert_eq!(run(&["service".into(), "install".into(), ps(&model)]), ok);
        let copy = task_dir().join("corral-servizio.xml");
        let xml = from_utf16(&fs::read(&copy).unwrap());
        let exe = ps(&env::current_exe().unwrap());
        assert!(xml.contains(&format!("<Command>{}</Command>", xml_text(&exe))), "{xml}");
        let args = format!(
            "--home {} start {} --foreground --service corral-servizio",
            win_word(&ps(&BASE)).unwrap(),
            win_word(&ps(&model)).unwrap()
        );
        assert!(xml.contains(&format!("<Arguments>{}</Arguments>", xml_text(&args))), "{xml}");
        assert!(!xml.to_lowercase().contains("conhost") && !xml.to_lowercase().contains("cmd.exe"));
        assert!(!startup.exists() && !old_task.exists(), "the older kinds replaced");
        assert_eq!(names(service_kinds("corral-servizio")), [WinService::Task]);
        assert_eq!(run(&["service".into(), "list".into()]), ok);
        assert_eq!(run(&["service".into(), "remove".into(), "servizio".into()]), ok);
        assert!(!copy.exists());
        // each older kind alone is removed too; a file of another program by that name isn't Corral's
        fs::write(&startup, script).unwrap();
        assert_eq!(run(&["service".into(), "remove".into(), "corral-servizio.cmd".into()]), ok);
        assert!(!startup.exists());
        fs::write(&old_task, script).unwrap();
        assert_eq!(run(&["service".into(), "remove".into(), "servizio".into()]), ok);
        assert!(!old_task.exists());
        fs::write(&startup, "@echo off\r\nstart notepad\r\n").unwrap();
        assert_eq!(run(&["service".into(), "remove".into(), "servizio".into()]), Some(ExitCode::FAILURE));
        assert!(startup.exists());
        let _ = fs::remove_file(startup);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn restart_finds_how_it_was_started() {
        let dir = std::env::temp_dir().join(format!("corral-restart-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let model = dir.join("Qwen3-8B-Q4_K_M.gguf");
        fs::write(&model, "gguf").unwrap();
        let mut state = State::default();
        let alias = |a: &str| Preset::from([("alias".to_string(), a.to_string())]);
        let named = state.presets.entry(ps(&model)).or_default();
        named.insert("default".into(), Preset::new());
        named.insert("veloce".into(), alias("rapido"));
        named.insert("lungo".into(), alias("rapido"));
        state.preset_sel.insert(ps(&model), "lungo".into());
        state.routers.insert("lavoro".into(), router::Profile::default());
        let mut r = run_file(1, "rapido", 8080, false);
        r.info.model = ps(&model);
        let preset_of = |r: &RunFile| match restart_target(&state, r) {
            Ok(Target::Model { preset, .. }) => preset,
            _ => Some("?".into()),
        };
        // two presets have its alias: the one in use
        assert_eq!(preset_of(&r), Some("lungo".into()));
        r.info.alias = "Qwen3-8B".into(); // the default alias: the preset that keeps it
        assert_eq!(preset_of(&r), Some("default".into()));
        r.info.alias = "sconosciuto".into(); // none: the one in use, as `start` without --preset
        assert_eq!(preset_of(&r), None);
        let words = Target::Model { path: model.clone(), preset: Some("lungo".into()) }.start_words();
        assert_eq!(words, [ps(&model), "--preset".into(), "lungo".into()]);
        // a router: its profile, while it exists
        let mut r = run_file(2, "lavoro", 8081, true);
        assert!(matches!(restart_target(&state, &r), Ok(Target::Profile(p)) if p == "lavoro"));
        r.info.alias = "sparito".into();
        assert!(restart_target(&state, &r).is_err());
        let mut r = run_file(3, "x", 8082, false);
        r.info.model = ps(&dir.join("manca.gguf"));
        assert!(restart_target(&state, &r).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    fn status(id: &str, state: &str) -> router::Status {
        router::Status { id: id.into(), state: state.into(), ..Default::default() }
    }

    /// What `status` asked a single server and a router with two models.
    fn lives() -> Vec<Live> {
        let mut failed = status("emb", "unloaded");
        (failed.failed, failed.exit) = (true, Some(1));
        vec![
            Live { health: "ok", models: vec![] },
            Live { health: "ok", models: vec![status("coder", "loaded"), failed] },
        ]
    }

    /// A single server and a router with two models, as `fleet::probe` sees them.
    fn fleet_of_two() -> Fleet {
        use fleet::{Device, Mem, SlotCtx, State as S};
        let single = Item {
            key: "101".into(),
            name: "qwen3-8b".into(),
            model_id: "qwen3-8b".into(),
            pids: vec![101],
            uptime_s: Some(125),
            slots: Some((1, 2)),
            ctx: vec![SlotCtx { used: 300, total: 4096, busy: true }, SlotCtx { used: 0, total: 4096, busy: false }],
            queue: Some(0),
            processing: Some(1),
            tokens_in: Some(1200),
            tokens_out: Some(400),
            gen_secs: Some(10.0),
            memory: vec![
                Mem { dev: Dev::Gpu(0), bytes: Some(5222 << 20), source: MemSource::Process },
                Mem { dev: Dev::Ram, bytes: Some(512 << 20), source: MemSource::Process },
            ],
            ..Item::default()
        };
        let router = Item {
            key: "202".into(),
            kind: Kind::Router,
            name: "lavoro \"A\"".into(),
            pids: vec![202, 303],
            uptime_s: Some(7_500),
            queue: Some(1),
            processing: Some(2),
            tokens_out: Some(50),
            // Windows: the driver doesn't say a process's VRAM
            memory: vec![
                Mem { dev: Dev::Gpus, bytes: None, source: MemSource::Process },
                Mem { dev: Dev::Ram, bytes: Some(50 << 20), source: MemSource::Process },
            ],
            ..Item::default()
        };
        let coder = Item {
            key: "202/coder".into(),
            kind: Kind::Model,
            parent: Some("202".into()),
            name: "coder".into(),
            model_id: "coder".into(),
            pids: vec![303],
            uptime_s: Some(90),
            queue: Some(1),
            processing: Some(2),
            tokens_out: Some(50),
            memory: vec![Mem { dev: Dev::Gpu(0), bytes: Some(4 << 30), source: MemSource::Measured }],
            ..Item::default()
        };
        let emb = Item {
            key: "202/emb".into(),
            kind: Kind::Model,
            parent: Some("202".into()),
            name: "emb".into(),
            model_id: "emb".into(),
            state: S::Failed { code: Some(1) },
            ..Item::default()
        };
        let gpu = Device {
            dev: Some(Dev::Gpu(0)),
            name: "RTX".into(),
            total_mib: Some(12288),
            used_mib: Some(9216),
            free_mib: Some(3072),
            ..Device::default()
        };
        let ram = Device { dev: Some(Dev::Ram), name: "RAM".into(), free_mib: Some(8192), ..Device::default() };
        Fleet {
            at: 1_700_000_200,
            items: vec![single, router, coder, emb],
            devices: vec![gpu, ram],
            servers: 2,
            models_up: 2,
            queued: 1,
        }
    }

    #[test]
    fn ps_shows_the_tree_with_memory_and_its_source() {
        let table = ps_table(&fleet_of_two());
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 7, "{table}");
        let cols = |l: &str| l.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert_eq!(
            cols(lines[0]),
            ["PID", "NOME", "STATO", "VRAM", "RAM", "MEMORIA", "DA", "CONTESTO", "SLOT", "CODA", "TOK/S", "DA"]
        );
        assert_eq!(
            cols(lines[1]),
            [
                "101", "qwen3-8b", "pronto", "5.1", "GiB", "512.0", "MiB", "processo", "300/8192", "1/2", "0", "40.0",
                "2m"
            ]
        );
        // a router: its own process (VRAM not said: n/d, never 0), no slots of its own
        assert!(lines[2].starts_with("202      lavoro \"A\" (router)"), "{table}");
        assert_eq!(cols(lines[2])[5..], ["n/d", "50.0", "MiB", "processo", "1", "n/d", "2h05"]);
        // its model: what llama.cpp measured; slots and context not read (n/d), no pid of its own
        assert!(lines[3].starts_with("           · coder"), "{table}");
        assert_eq!(cols(lines[3])[3..], ["4.0", "GiB", "—", "llama.cpp", "n/d", "n/d", "1", "n/d", "1m"]);
        // a model that failed holds nothing: no figures at all
        assert_eq!(cols(lines[4]), ["·", "emb", "fallito", "(codice", "1)"]);
        assert_eq!(lines[5], "GPU 0 RTX: 9.0 GiB in uso su 12.0 GiB · 3.0 GiB libera");
        assert_eq!(lines[6], "RAM: 8.0 GiB disponibile");
        // --json: the fleet as it serializes
        let v = fleet_of_two().json();
        assert_eq!(v["items"][2]["parent"], "202");
        assert_eq!(v["items"][2]["memory"][0]["source"], "measured");
        assert_eq!(v["items"][1]["memory"][0]["bytes"], Value::Null);
    }

    #[test]
    fn top_matches_two_probes_by_key() {
        let now = top_lines(&fleet_of_two());
        assert_eq!(now.len(), 4);
        assert_eq!(now[2].key, "202/coder");
        // a second look 2 s later: 100 more tokens generated
        let mut later = now.clone();
        later[0].generated = Some((600, Some(14.0)));
        let table = top_table(&later, &now, 2.0);
        let lines: Vec<&str> = table.lines().collect();
        assert!(lines[0].starts_with("NOME") && lines[0].ends_with("GENERATI"));
        // the column counts the requests in progress and those waiting: its header says so, over it
        let end = |l: &str, w: &str| l.find(w).map(|i| l[..i + w.len()].chars().count());
        assert_eq!(end(lines[0], "IN CORSO+CODA"), end(lines[2], "2+1"));
        fn cols(l: &str) -> Vec<&str> {
            l.split_whitespace().rev().take(4).collect()
        }
        assert_eq!(cols(lines[1]), ["600", "42.9", "100.0", "1"]); // generated, average, now, requests
        assert_eq!(cols(lines[2]), ["50", "n/d", "0.0", "2+1"]); // a router: its models' sum, no own average
        assert_eq!(cols(lines[3]), ["50", "n/d", "0.0", "2+1"]); // running + waiting
        assert_eq!(cols(lines[4]), ["n/d", "n/d", "n/d", "n/d"]);
        assert!(lines[4].contains("· emb") && lines[4].contains("fallito"));
        // the first look: no "now" yet
        assert_eq!(cols(top_table(&now, &[], 0.0).lines().nth(1).unwrap()), ["400", "40.0", "n/d", "1"]);
        // a server that came back under the same pid but counts from 0: no negative rate
        let mut reset = now.clone();
        reset[0].generated = Some((10, Some(1.0)));
        assert_eq!(cols(top_table(&reset, &now, 2.0).lines().nth(1).unwrap())[2], "0.0");
    }

    #[test]
    fn status_lists_router_models() {
        let servers = [run_file(101, "qwen3-8b", 8080, false), run_file(202, "lavoro", 8081, true)];
        let table = status_table(&servers, &lives());
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 5, "{table}");
        assert!(lines[1].starts_with("101      qwen3-8b") && lines[1].ends_with("qwen.gguf"));
        assert_eq!(lines[3].trim(), format!("· coder{}caricato", " ".repeat(43)), "{table}");
        assert!(lines[4].ends_with("fallito (codice 1)"));
    }

    /// The same preset started twice (the second on the next port): every series is still one.
    #[test]
    fn prometheus_series_are_unique() {
        let one = |key: &str, pid: u32| Item {
            key: key.into(),
            kind: fleet::Kind::Server,
            name: "Qwen".into(),
            model_id: "Qwen".into(),
            pids: vec![pid],
            requests: Some(1),
            ..Item::default()
        };
        let f = Fleet { items: vec![one("1", 11), one("2", 12)], ..Fleet::default() };
        let text = prom_text(&f, "box");
        let series: Vec<&str> =
            text.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.rsplit_once(' ')).map(|x| x.0).collect();
        let mut unique = series.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(series.len(), unique.len(), "{text}");
        assert!(text.contains(r#"corral_server_up{server="Qwen",pid="12",host="box",router="false"} 1"#), "{text}");
    }

    /// The service's look at state.json for its rules: a file being written (or broken) is not
    /// moved aside, as `load_state` would do; the rules stay as they were.
    #[test]
    fn a_service_reads_the_state_without_moving_it() {
        let dir = std::env::temp_dir().join(format!("corral-cli-state-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        fs::write(&path, r#"{"version": 2, "routers": {"#).unwrap();
        assert!(state_as_saved(&path).is_none());
        assert!(path.exists() && !dir.join("state.json.bad").exists(), "left where it is");
        fs::write(&path, r#"{"version": 2, "routers": {"duo": {"models": [], "rules": {"a": {"pin": true}}}}}"#)
            .unwrap();
        assert!(state_as_saved(&path).unwrap().routers["duo"].rules["a"].pin);
        assert!(state_as_saved(&dir.join("none.json")).is_none());
        let _ = fs::remove_dir_all(dir);
    }

    /// A router's keys as its profile stores them; a model's from the preset its run file names
    /// (none recorded: not known).
    #[test]
    fn stored_keys_of_a_router_and_of_a_model() {
        let mut state = State::default();
        let mut prof = router::Profile::default();
        let mut k = preset::Keys::default();
        k.general.push("main".into());
        router::set_keys(&mut prof, &k);
        state.routers.insert("duo".into(), prof);
        let run = |router: bool, alias: &str, settings: Vec<(String, String)>| RunFile {
            info: crate::dashboard::Info { alias: alias.into(), router, settings, ..Default::default() },
            ..RunFile::default()
        };
        assert_eq!(stored_keys(&state, &run(true, "duo", vec![])).as_deref(), Some("main"));
        assert_eq!(stored_keys(&state, &run(true, "gone", vec![])), None);
        assert_eq!(stored_keys(&state, &run(false, "x", vec![])), None, "no preset recorded");
        let named = vec![("preset".to_string(), "nope".to_string())];
        assert_eq!(stored_keys(&state, &run(false, "x", named)), None, "a preset that isn't there");
    }

    #[test]
    fn prometheus_text() {
        let text = prom_text(&fleet_of_two(), "pc \"uno\"");
        let lines: Vec<&str> = text.lines().collect();
        let has = |l: &str| lines.contains(&l);
        let samples = |name: &str| lines.iter().filter(|l| l.starts_with(&format!("{name}{{"))).count();
        assert!(has("# TYPE corral_server_up gauge"));
        assert!(has(r#"corral_server_up{server="qwen3-8b",pid="101",host="pc \"uno\"",router="false"} 1"#), "{text}");
        assert!(has(r#"corral_server_up{server="lavoro \"A\"",pid="202",host="pc \"uno\"",router="true"} 1"#));
        assert!(has(
            r#"corral_server_start_time_seconds{server="lavoro \"A\"",pid="202",host="pc \"uno\""} 1699992700"#
        ));
        // per model: server, model, host
        let coder = r#"server="lavoro \"A\"",pid="202",model="coder",host="pc \"uno\"""#;
        let qwen = r#"server="qwen3-8b",pid="101",model="qwen3-8b",host="pc \"uno\"""#;
        assert!(has(&format!("corral_model_state{{{coder},state=\"ready\"}} 1")));
        assert!(has(
            r#"corral_model_state{server="lavoro \"A\"",pid="202",model="emb",host="pc \"uno\"",state="failed"} 1"#
        ));
        assert!(has(&format!("corral_requests_deferred{{{coder}}} 1")));
        assert!(has(&format!("corral_requests_processing{{{qwen}}} 1")));
        assert_eq!(samples("corral_requests_processing"), 2, "the router's sum isn't counted again");
        assert!(has(&format!("corral_tokens_predicted_seconds_total{{{qwen}}} 10")));
        assert!(has(&format!("corral_context_used_tokens{{{qwen}}} 300")));
        assert!(has(&format!("corral_context_size_tokens{{{qwen}}} 8192")));
        assert!(has(&format!("corral_slots_busy{{{qwen}}} 1")));
        assert!(has(&format!("corral_memory_bytes{{{coder},device=\"gpu0\",source=\"measured\"}} 4294967296")));
        assert!(has(&format!("corral_memory_bytes{{{qwen},device=\"ram\",source=\"process\"}} 536870912")));
        // the router's own process: model ""; its VRAM not said, so not there at all
        assert!(has(
            r#"corral_memory_bytes{server="lavoro \"A\"",pid="202",model="",host="pc \"uno\"",device="ram",source="process"} 52428800"#
        ));
        assert_eq!(samples("corral_memory_bytes"), 4);
        assert!(has(r#"corral_gpu_memory_total_bytes{host="pc \"uno\"",gpu="0",name="RTX"} 12884901888"#));
        assert!(has(r#"corral_ram_available_bytes{host="pc \"uno\""} 8589934592"#));
        // only what is known: nothing measured nothing said
        assert!(!text.contains("corral_requests_total") && !text.contains("corral_generation_tokens_per_second"));
        assert!(!text.contains("n/d") && !text.contains("NaN"));
        assert_eq!(label("a\\b\"c\nd"), "a\\\\b\\\"c\\nd");
        // no servers: the servers' family still says what it is
        let empty = prom_text(&Fleet::default(), "pc");
        assert!(empty.starts_with("# HELP corral_server_up") && !empty.contains("corral_memory_bytes"));
        assert!(!this_host().is_empty());
    }

    /// The commands against the fake llama.cpp: what they start runs for real (a fake
    /// llama-server, a fake router), the data folder is the tests'.
    pub(crate) mod on_the_fake_llama_cpp {
        use super::*;
        use crate::fake;
        use crate::tui::tests::{free_port, import_turn};

        /// A model outside the folders Corral scans: the screens' tests count the models there.
        pub(crate) fn model(name: &str) -> PathBuf {
            let p = BASE.parent().expect("test folder").join("cli-models").join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, crate::fake::gguf(36, 0, 40960, 4096)).unwrap();
            p
        }

        fn run_words(args: &[&str]) -> Option<ExitCode> {
            run(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
        }

        /// Stop the servers with these aliases, even if the test fails.
        struct Stop(&'static [&'static str]);

        impl Drop for Stop {
            fn drop(&mut self) {
                for r in server::running_now().into_iter().filter(|r| self.0.contains(&r.info.alias.as_str())) {
                    server::stop_pid(r.pid, Duration::from_secs(5));
                }
            }
        }

        fn mine(alias: &str) -> Vec<RunFile> {
            server::running_now().into_iter().filter(|r| r.info.alias == alias).collect()
        }

        fn wait_for(what: impl Fn() -> bool) -> bool {
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(20) {
                if what() {
                    return true;
                }
                thread::sleep(Duration::from_millis(50));
            }
            false
        }

        /// A Windows service's corral.exe (`start … --service NAME`) on the fake llama.cpp: a server
        /// that crashes is started 4 times (3 tries again), then the service fails; one stopped on
        /// purpose ends the service with success, not started again.
        #[test]
        fn a_service_s_tries_on_the_fake_llama_cpp() {
            let _disk = fake::disk();
            let _servers = fake::shared_servers();
            let _stop = Stop(&["Servito"]);
            let _turn = import_turn();
            let inst = installs::import_dir(&fake::llama_cpp()).unwrap();
            let crashing = model("Rotto-Q4_K_M.gguf");
            let fine = model("Servito-Q4_K_M.gguf");
            let mut state = State { install: Some(inst.name.clone()), ..Default::default() };
            for (m, alias) in [(&crashing, "crash-servizio"), (&fine, "Servito")] {
                let mut p = preset::defaults(m);
                p.insert("port".into(), free_port());
                p.insert("alias".into(), alias.into());
                preset::put_named(&mut state, m, "default", &p);
            }
            save_state(&state).unwrap();
            let args = |m: &Path| vec![ps(m), "--foreground".into(), "--service".into(), "corral-prova".into()];
            let words =
                split(&args(&crashing), &["--preset", "--profile", "--service"], &["--foreground"]).ok().unwrap();
            let mut tries = 0;
            let code = service_loop(
                || {
                    tries += 1;
                    start_once(&words)
                },
                Duration::ZERO,
            );
            assert_eq!((code.ok(), tries), (Some(ExitCode::FAILURE), 4), "started 4 times, then given up");
            // the whole command, as the task runs it
            let mut all = vec!["start".to_string()];
            all.extend(args(&fine));
            let service = thread::spawn(move || run(&all));
            assert!(wait_for(|| mine("Servito").iter().any(|r| r.foreground)), "the service's server runs");
            assert_eq!(run_words(&["stop", "Servito"]), Some(ExitCode::SUCCESS));
            assert_eq!(service.join().unwrap(), Some(ExitCode::SUCCESS), "stopped on purpose: success");
            assert!(mine("Servito").is_empty(), "not started again");
            let _ = installs::remove(&inst);
        }

        /// `corral start` of a model running already: refused (it names where), unless --another;
        /// with --foreground (a service started again after its Corral died) it stays with the
        /// running one, as if it had started it: a stop asked for ends it with success.
        #[test]
        fn a_second_start_finds_the_first() {
            let _disk = fake::disk();
            let _servers = fake::shared_servers();
            let _stop = Stop(&["Doppio"]);
            let _turn = import_turn();
            let inst = installs::import_dir(&fake::llama_cpp()).unwrap();
            let m = model("Doppio-Q4_K_M.gguf");
            let mut state = State { install: Some(inst.name.clone()), ..Default::default() };
            let mut p = preset::defaults(&m);
            p.insert("port".into(), free_port());
            p.insert("alias".into(), "Doppio".into());
            preset::put_named(&mut state, &m, "default", &p);
            save_state(&state).unwrap();
            assert_eq!(run_words(&["start", &ps(&m)]), Some(ExitCode::SUCCESS));
            let first = mine("Doppio").remove(0);
            assert_eq!(run_words(&["start", &ps(&m)]), Some(ExitCode::FAILURE), "running already");
            assert_eq!(mine("Doppio").len(), 1, "no second copy");
            assert_eq!(run_words(&["start", &ps(&m), "--another"]), Some(ExitCode::SUCCESS));
            let copies = mine("Doppio");
            assert_eq!(copies.len(), 2, "asked for: another copy");
            let other = copies.iter().find(|r| r.pid != first.pid).unwrap().pid;
            assert_eq!(run_words(&["stop", "--pid", &other.to_string()]), Some(ExitCode::SUCCESS));
            // the service started again: it stays with the first
            let words = vec!["start".to_string(), ps(&m), "--foreground".into()];
            let service = thread::spawn(move || run(&words));
            assert!(wait_for(|| mine("Doppio").iter().any(|r| r.foreground)), "taken on");
            let r = mine("Doppio").remove(0);
            assert_eq!((r.pid, r.keep, r.owner), (first.pid, false, std::process::id()), "the same server, its own");
            assert_eq!(run_words(&["stop", "Doppio"]), Some(ExitCode::SUCCESS));
            assert_eq!(service.join().unwrap(), Some(ExitCode::SUCCESS), "a stop asked for: not a crash");
            assert!(mine("Doppio").is_empty());
            let _ = installs::remove(&inst);
        }

        /// `corral start` marks its model used, as the interface does; a server under `start
        /// --foreground` (a service's) isn't restarted by `corral restart` (its service would stay
        /// stopped and the new one run outside it), but `corral stop` still stops it; `watch` sends
        /// its keys as stored, for the other computer's client configs.
        #[test]
        fn start_marks_used_and_a_service_s_server_is_left_to_its_service() {
            let _disk = fake::disk();
            let _servers = fake::shared_servers();
            let _stop = Stop(&["Servizio", "uso"]);
            let _turn = import_turn();
            let inst = installs::import_dir(&fake::llama_cpp()).unwrap();
            let m = model("Servizio-Q4_K_M.gguf");
            let mut state = State { install: Some(inst.name.clone()), ..Default::default() };
            // a profile: each of its models is used now
            let entry = router::Entry { id: "beta".into(), model: ps(&m), ..Default::default() };
            let mut prof = router::Profile { models: vec![entry], ..Default::default() };
            prof.opts.insert("port".into(), free_port());
            state.routers.insert("uso".into(), prof);
            let mut p = preset::defaults(&m);
            p.insert("port".into(), free_port());
            p.insert("alias".into(), "Servizio".into());
            let keys = "generale,telefono=Abcdefghij0123456789Abcdefghij0123456789";
            p.insert("api_key".into(), keys.into());
            preset::put_named(&mut state, &m, "default", &p);
            save_state(&state).unwrap();
            assert_eq!(run_words(&["start", "--profile", "uso"]), Some(ExitCode::SUCCESS));
            let saved = state_as_saved(&BASE.join("state.json")).unwrap();
            assert!(saved.last_used.contains_key(&ps(&m)), "marked used: {:?}", saved.last_used);
            assert_eq!(saved.last_model.as_deref(), Some(ps(&m).as_str()));
            assert_eq!(run_words(&["stop", "uso"]), Some(ExitCode::SUCCESS));
            // the model as a service
            let words = vec!["start".to_string(), ps(&m), "--foreground".into()];
            let service = thread::spawn(move || run(&words));
            assert!(wait_for(|| mine("Servizio").iter().any(|r| r.foreground)), "running, in the foreground");
            let r = mine("Servizio").remove(0);
            assert_eq!(stored_keys(&saved, &r).as_deref(), Some(keys), "the keys as stored");
            assert_eq!(run_words(&["restart", "Servizio"]), Some(ExitCode::FAILURE));
            assert_eq!(mine("Servizio").first().map(|x| x.pid), Some(r.pid), "not restarted");
            assert_eq!(run_words(&["stop", "Servizio"]), Some(ExitCode::SUCCESS));
            assert_eq!(service.join().unwrap(), Some(ExitCode::SUCCESS), "a stop asked for: not a crash");
            let _ = installs::remove(&inst);
        }

        #[test]
        fn ps_top_prom_and_a_restart_with_the_preset_it_ran() {
            let _disk = fake::disk();
            let _servers = fake::shared_servers();
            let _stop = Stop(&["Flotta"]);
            let _turn = import_turn();
            let inst = installs::import_dir(&fake::llama_cpp()).unwrap();
            let m = model("Flotta-Q4_K_M.gguf");
            let mut state = State { install: Some(inst.name.clone()), ..Default::default() };
            let mut p = preset::defaults(&m);
            p.insert("port".into(), free_port());
            p.insert("alias".into(), "Flotta".into());
            preset::put_named(&mut state, &m, "default", &p);
            p.insert("ctx".into(), "8192".into());
            preset::put_named(&mut state, &m, "veloce", &p);
            preset::select_preset(&mut state, &m, "default");
            save_state(&state).unwrap();
            let ok = Some(ExitCode::SUCCESS);
            assert_eq!(run_words(&["start", &ps(&m), "--preset", "veloce"]), ok);
            let first = mine("Flotta");
            assert_eq!(first.len(), 1);
            assert_eq!(first[0].info.preset(), "veloce", "the run file names the preset");
            // the fleet as ps, top and --prom read it: keyed by pid, numbers from its API
            let key = first[0].pid.to_string();
            let f = fleet::probe(&server::running_now(), &state);
            let i = f.get(&key).expect("its pid is its key");
            assert_eq!((i.state.clone(), i.preset.as_str()), (fleet::State::Ready, "veloce"));
            assert_eq!((i.slots, i.tokens_out, i.queue), (Some((1, 2)), Some(340), Some(0)));
            assert_eq!(i.ctx.iter().map(|c| c.used).sum::<u64>(), 120); // prompt + generated
            assert!(ps_table(&f).lines().any(|l| l.contains("Flotta") && l.contains("pronto")));
            let prom = prom_text(&f, "pc");
            let series = format!(
                "corral_tokens_predicted_total{{server=\"Flotta\",pid=\"{key}\",model=\"Flotta\",host=\"pc\"}} 340"
            );
            assert!(prom.contains(&series), "{prom}");
            let again = top_lines(&fleet::probe(&server::running_now(), &state));
            assert!(again.iter().any(|l| l.key == key && l.generated == Some((340, None))));
            for words in [&["ps"][..], &["ps", "--json"], &["top", "--once"], &["status", "--prom"]] {
                assert_eq!(run_words(words), ok, "{words:?}");
            }
            // restarted with the preset it ran, not the one selected (both have its alias)
            assert_eq!(run_words(&["restart", "Flotta"]), ok);
            let second = mine("Flotta");
            assert_eq!(second.len(), 1);
            assert_ne!(second[0].pid, first[0].pid);
            assert_eq!(second[0].info.preset(), "veloce");
            assert!(second[0].cmd.windows(2).any(|w| w[1] == "8192"), "{:?}", second[0].cmd);
            assert_eq!(run_words(&["stop", "Flotta"]), ok);
            let _ = installs::remove(&inst);
        }

        /// What a service runs: `start --foreground` applies the router's rules (a pinned model
        /// the router has unloaded is loaded again), and a `corral stop` ends it with 0, so the
        /// service manager (Windows: the task's script) doesn't start it again.
        #[test]
        fn a_service_applies_the_rules_and_a_stop_asked_for_is_not_a_crash() {
            let _disk = fake::disk();
            let _servers = fake::shared_servers();
            let _stop = Stop(&["squadra"]);
            let _turn = import_turn();
            let inst = installs::import_dir(&fake::llama_cpp()).unwrap();
            let m = model("Squadra-Q4_K_M.gguf");
            let mut state = State { install: Some(inst.name.clone()), ..Default::default() };
            let entry = router::Entry { id: "beta".into(), model: ps(&m), ..Default::default() };
            let mut prof = router::Profile { models: vec![entry], ..Default::default() };
            prof.opts.insert("port".into(), free_port());
            // the fake router lists beta unloaded
            router::set_rule(&mut prof, "beta", router::Rule { pin: true, ttl_min: None });
            state.routers.insert("squadra".into(), prof);
            save_state(&state).unwrap();
            let service = thread::spawn(|| run_words(&["start", "--profile", "squadra", "--foreground"]));
            assert!(wait_for(|| mine("squadra").len() == 1), "the router starts");
            let r = mine("squadra").remove(0);
            let loaded = || server::read_tail(&r.log, 1 << 20).contains("POST /models/load");
            assert!(wait_for(loaded), "the pin loads beta: {}", server::read_tail(&r.log, 4096));
            // ps: the router and its models under it
            let f = fleet::probe(&server::running_now(), &state);
            let key = r.pid.to_string();
            let kids: Vec<&str> = f.children(&key).map(|i| i.name.as_str()).collect();
            assert_eq!(kids, ["alpha", "beta", "gamma"]);
            assert!(f.get(&format!("{key}/beta")).is_some_and(|b| b.pinned));
            assert_eq!(run_words(&["stop", &key]), Some(ExitCode::SUCCESS));
            assert_eq!(service.join().unwrap(), Some(ExitCode::SUCCESS), "stopped on purpose: exit 0");
            let _ = installs::remove(&inst);
        }
    }
}
