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
                                           for a preset that uses other hosts' GPUs)
  corral status [--json | --prom]          the running servers (and each router's models);
                                           --prom: in the Prometheus text format
  corral ps [--json]                       every running model, the routers' ones too, with VRAM
  corral top [--once]                      requests and tok/s of every model, every 2 s
                                           (plain text, also over SSH; Ctrl+C exits)
  corral models [--json]                   the models (with their presets) and the profiles to start
  corral load <profile> <model-id>         load a model of a running multi-model profile
  corral unload <profile> <model-id>       unload it
  corral restart <name|port|pid>           stop a server and start it again the same way
  corral stop <name|port|pid> | --pid N | --all
                                           stop a server (a part of the name will do; a pid wins
                                           over a port), or all of them
  corral service install <model> [--preset NAME] | --profile NAME
                                           start it with the computer, and again if it crashes
                                           (Windows: a Task Scheduler task)
  corral service list                      the installed services
  corral service remove <name>             remove a service (and stop its server)
  <model>: the file's path, or its name or a part of it (e.g. qwen3-8b)";

const HELP_IT: &str = "\
comandi, senza interfaccia:
  corral start <modello> [--preset NOME]   avvia un modello e aspetta che sia pronto
  corral start --profile NOME              avvia un profilo multi-modello
                 --foreground              resta con il server fino alla fine (per i servizi, e
                                           per un preset che usa le GPU di altri host)
  corral status [--json | --prom]          i server attivi (e i modelli di ogni router);
                                           --prom: nel formato testo di Prometheus
  corral ps [--json]                       tutti i modelli attivi, anche quelli dei router, con la VRAM
  corral top [--once]                      richieste e tok/s di ogni modello, ogni 2 s
                                           (testo semplice, anche via SSH; Ctrl+C esce)
  corral models [--json]                   i modelli (con i loro preset) e i profili da avviare
  corral load <profilo> <id-modello>       carica un modello di un profilo multi-modello attivo
  corral unload <profilo> <id-modello>     lo scarica
  corral restart <nome|porta|pid>          ferma un server e lo riavvia allo stesso modo
  corral stop <nome|porta|pid> | --pid N | --all
                                           ferma un server (anche una parte del nome; un pid vale
                                           più di una porta), o tutti
  corral service install <modello> [--preset NOME] | --profile NOME
                                           lo avvia con il computer e lo riavvia se cade
                                           (Windows: un'attività dell'Utilità di pianificazione)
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

    /// What to start, and the hosts whose GPUs it uses (a model's preset may name some).
    fn launch(&self, state: &State, inst: &installs::Install, version: &str) -> Result<(Launch, Vec<String>), String> {
        match self {
            Target::Profile(name) => Ok((server::profile_launch(state, inst, version, name)?, vec![])),
            Target::Model { path, preset } => {
                let values = match preset {
                    Some(name) => preset::get_named(state, path, name),
                    None => preset::get_preset(state, path), // the one selected in the interface
                };
                Ok((server::model_launch(inst, version, path, &values), preset::rpc_hosts(&values)))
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
    let words = split(rest, &["--preset", "--profile"], &["--foreground"])?;
    let (state, problem) = load_state();
    if let Some(p) = problem {
        eprintln!("{} {p}", tr!("warning:", "attenzione:"));
    }
    let target = target(&state, &words)?;
    let inst = installs::active(&state).ok_or(tr!(
        "no llama.cpp install: add one from `corral`",
        "nessuna installazione di llama.cpp: aggiungine una da `corral`"
    ))?;
    let version = installs::version(&inst);
    let (mut launch, hosts) = target.launch(&state, &inst, &version)?;
    let in_foreground = words.flags.contains("--foreground");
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
        return Ok(foreground(s));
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
/// server's exit code becomes ours, so a crash is a failure that gets restarted. SIGTERM (the
/// service stopping) stops the server the graceful way first: the quit guard of `Server`.
fn foreground(mut s: Server) -> ExitCode {
    let mut ready = false;
    while s.running() {
        s.pump();
        if !ready && s.dash.m.health == "ok" {
            println!("{} {}/v1", tr!("ready:", "pronto:"), s.base);
            ready = true;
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
    if code == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// The last `n` lines of a log file.
fn last_lines(path: &Path, n: usize) -> Vec<String> {
    let text = server::read_tail(path, 16 << 10);
    let lines: Vec<&str> = text.lines().collect();
    let first = lines.len().saturating_sub(n);
    lines[first..].iter().map(|l| l.to_string()).collect()
}

/// "40s", "7m", "2h05" since the unix time `t`.
fn since(t: u64) -> String {
    let s = unix_now().saturating_sub(t);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        _ => format!("{}h{:02}", s / 3600, s % 3600 / 60),
    }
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
        print!("{}", prom_text(&sample(&servers, false, true)));
        return Ok(ExitCode::SUCCESS);
    }
    if servers.is_empty() {
        println!("{}", tr!("no servers running", "nessun server attivo"));
        return Ok(ExitCode::SUCCESS);
    }
    print!("{}", status_table(&servers, &sample(&servers, false, false)));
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
    for (r, live) in servers.iter().zip(sample(servers, false, false)) {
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
    let key = if out.is_terminal() { String::new() } else { run.api_key.clone() };
    // a failed write: the other side went away, nothing left to do
    let _ = stream(&mut out, &run, &lines, &key);
    Ok(ExitCode::SUCCESS)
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

/// What `watch` sends, until the server ends or a write fails.
pub(crate) fn stream(out: &mut impl Write, run: &RunFile, lines: &mpsc::Receiver<String>, key: &str) -> io::Result<()> {
    writeln!(out, "\u{1e}hello {}", json!({ "key": key }))?;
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
/// those whose name contains it (ignoring case). `stop` refuses a `what` that fits more than one.
fn named_servers<'a>(servers: &'a [RunFile], what: &str) -> Vec<&'a RunFile> {
    let port = |r: &RunFile| r.base.rsplit(':').next().unwrap_or_default().to_string();
    let lower = what.to_lowercase();
    let tests: [&dyn Fn(&RunFile) -> bool; 4] =
        [&|r| r.pid.to_string() == what, &|r| port(r) == what, &|r| r.info.alias.to_lowercase() == lower, &|r| {
            r.info.alias.to_lowercase().contains(&lower)
        }];
    for test in tests {
        let found: Vec<&RunFile> = servers.iter().filter(|r| test(r)).collect();
        if !found.is_empty() {
            return found;
        }
    }
    vec![]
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

/// A running server as `ps`, `top`, `status` and `--prom` show it: what its run file says and
/// what it answered.
#[derive(Clone, Debug, Default)]
pub(crate) struct Live {
    pub pid: u32,
    pub name: String,
    pub url: String,
    pub router: bool,
    /// the model's path; a router's "3 models"
    pub model: String,
    pub started: u64,
    /// ok, loading, error, no-answer (as `status --json` says it)
    pub health: &'static str,
    /// MiB its process holds on the GPUs (None = not known: no NVIDIA, or not asked)
    pub vram: Option<u64>,
    /// its /metrics (a single server; empty = not enabled or not asked)
    pub prom: BTreeMap<String, f64>,
    /// a router's models (GET /models), with the /metrics of the loaded ones when asked
    pub models: Vec<router::Status>,
}

/// GET `path` from a local server (2 s at most).
fn api_get(base: &str, key: &str, path: &str) -> Option<ureq::Response> {
    let r = HTTP.get(&format!("{base}{path}")).timeout(Duration::from_secs(2));
    let r = if key.is_empty() { r } else { r.set("Authorization", &format!("Bearer {key}")) };
    r.call().ok()
}

fn api_prom(base: &str, key: &str, path: &str) -> BTreeMap<String, f64> {
    api_get(base, key, path).and_then(|r| r.into_string().ok()).map(|t| server::parse_prom(&t)).unwrap_or_default()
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

/// Ask every server in `servers`: health, a router's models; `vram`: the MiB each process holds
/// with the processes under it; `metrics`: /metrics, a router's per loaded model.
fn sample(servers: &[RunFile], vram: bool, metrics: bool) -> Vec<Live> {
    let mut out = vec![];
    let mut gpus = None; // one look at the GPUs for all of them
    for r in servers {
        let health = health_word(server::health_of(&r.base, &r.api_key));
        let mut live = Live {
            pid: r.pid,
            name: r.info.alias.clone(),
            url: r.base.clone(),
            router: r.info.router,
            model: r.info.model.clone(),
            started: r.started,
            health,
            ..Live::default()
        };
        if health == "ok" && r.info.router {
            let models = api_get(&r.base, &r.api_key, "/models").and_then(|resp| resp.into_json::<Value>().ok());
            live.models = models.map(|v| router::parse_models(&v)).unwrap_or_default();
            // autoload=false: asking an unloaded model's metrics would load it
            for m in live.models.iter_mut().filter(|m| metrics && m.state == "loaded") {
                m.prom = api_prom(&r.base, &r.api_key, &format!("/metrics?model={}&autoload=false", m.id));
            }
        } else if health == "ok" && metrics {
            live.prom = api_prom(&r.base, &r.api_key, "/metrics");
        }
        if vram {
            live.vram = gpus.get_or_insert_with(gpu::sample).held(r.pid).0; // a router's models too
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

/// "5.1 GiB", "800 MiB", "n/a".
fn vram_text(mib: Option<u64>) -> String {
    match mib {
        Some(m) if m >= 1024 => format!("{:.1} GiB", m as f64 / 1024.0),
        Some(m) => format!("{m} MiB"),
        None => tr!("n/a", "n/d").into(),
    }
}

/// `corral ps`: one line per server, and under each router one per model it reports.
pub(crate) fn ps_table(rows: &[Live]) -> String {
    let head = if crate::lang::italian() {
        ["PID", "NOME", "STATO", "INDIRIZZO", "DA", "VRAM"]
    } else {
        ["PID", "NAME", "STATE", "ADDRESS", "UP", "VRAM"]
    };
    let [pid, name, state, address, up, vram] = head;
    let mut out = format!("{pid:<8} {name:<28} {state:<16} {address:<26} {up:<6} {vram}\n");
    for r in rows {
        let name = if r.router { format!("{} (router)", r.name) } else { r.name.clone() };
        out += &format!(
            "{:<8} {:<28} {:<16} {:<26} {:<6} {}\n",
            r.pid,
            clip(&name, 28),
            health_text(r.health),
            r.url,
            since(r.started),
            vram_text(r.vram)
        );
        for m in &r.models {
            let name = clip(&format!("  · {}", m.id), 28);
            match model_memory(m) {
                // what the router measured it takes, under VRAM (GPUs and RAM together)
                Some(mib) => {
                    out += &format!(
                        "{:<8} {name:<28} {:<16} {:<26} {:<6} {}\n",
                        "",
                        model_state(m),
                        "",
                        "",
                        vram_text(Some(mib))
                    )
                }
                None => out += &format!("{:<8} {name:<28} {}\n", "", model_state(m)),
            }
        }
    }
    out
}

/// `corral ps --json`.
pub(crate) fn ps_json(rows: &[Live]) -> Value {
    let servers: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "pid": r.pid,
                "name": r.name,
                "url": r.url,
                "router": r.router,
                "model": r.model,
                "health": r.health,
                "started": r.started,
                "uptime": unix_now().saturating_sub(r.started),
                "vram_mib": r.vram,
                "models": models_json_of(&r.models),
            })
        })
        .collect();
    json!({ "servers": servers })
}

fn models_json_of(models: &[router::Status]) -> Vec<Value> {
    let bytes = |m: &router::Status| m.memory.as_ref().and_then(|x| x.effective.as_ref()).map(|u| u.bytes());
    models
        .iter()
        .map(|m| json!({ "id": m.id, "state": m.state, "failed": m.failed, "exit_code": m.exit, "memory_bytes": bytes(m) }))
        .collect()
}

/// MiB a loaded router model takes, as the router measured it (only with --models-memory-margin).
fn model_memory(m: &router::Status) -> Option<u64> {
    let used = m.memory.as_ref()?.effective.as_ref()?.bytes();
    (used > 0).then_some(used >> 20)
}

fn list_running(rest: &[String]) -> Result<ExitCode, Fail> {
    let words = split(rest, &[], &["--json"])?;
    if let Some(extra) = words.plain.first() {
        return Err(Fail::Usage(trf!("one word too many: {extra}", "parola in più: {extra}")));
    }
    let rows = sample(&server::running_now(), true, false);
    if words.flags.contains("--json") {
        println!("{}", serde_json::to_string_pretty(&ps_json(&rows)).unwrap_or_default());
    } else if rows.is_empty() {
        println!("{}", tr!("no servers running", "nessun server attivo"));
    } else {
        print!("{}", ps_table(&rows));
    }
    Ok(ExitCode::SUCCESS)
}

/// One line of `top`: a server, or a model of a router (`id`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TopLine {
    pub key: (u32, String),
    pub name: String,
    pub state: String,
    /// requests running, waiting
    pub requests: Option<(f64, f64)>,
    /// tokens generated so far, and the seconds spent generating them
    pub generated: Option<(f64, f64)>,
}

fn top_line(pid: u32, id: &str, name: String, state: String, prom: &BTreeMap<String, f64>) -> TopLine {
    let p = |k: &str| prom.get(k).copied();
    let requests = p("requests_processing").map(|run| (run, p("requests_deferred").unwrap_or(0.0)));
    let generated = p("tokens_predicted_total").map(|n| (n, p("tokens_predicted_seconds_total").unwrap_or(0.0)));
    TopLine { key: (pid, id.to_string()), name, state, requests, generated }
}

pub(crate) fn top_lines(rows: &[Live]) -> Vec<TopLine> {
    let mut out = vec![];
    for r in rows {
        let name = if r.router { format!("{} (router)", r.name) } else { r.name.clone() };
        out.push(top_line(r.pid, "", name, health_text(r.health).into(), &r.prom));
        for m in &r.models {
            out.push(top_line(r.pid, &m.id, format!("  · {}", m.id), model_state(m), &m.prom));
        }
    }
    out
}

/// `corral top`'s table: tok/s now from the tokens generated since `before` (`secs` earlier),
/// the average from llama-server's own count. "—" where the server has no /metrics (--metrics).
pub(crate) fn top_table(lines: &[TopLine], before: &[TopLine], secs: f64) -> String {
    let head = if crate::lang::italian() {
        ["NOME", "STATO", "RICHIESTE", "T/S ORA", "T/S MEDIA", "GENERATI"]
    } else {
        ["NAME", "STATE", "REQUESTS", "T/S NOW", "T/S AVG", "GENERATED"]
    };
    let [name, state, requests, now, avg, generated] = head;
    let mut out = format!("{name:<30} {state:<16} {requests:>10} {now:>9} {avg:>9} {generated:>10}\n");
    let dash = || "—".to_string();
    for l in lines {
        let req =
            l.requests.map_or_else(
                dash,
                |(run, wait)| {
                    if wait > 0.0 { format!("{run:.0}+{wait:.0}") } else { format!("{run:.0}") }
                },
            );
        let previous = before.iter().find(|b| b.key == l.key).and_then(|b| b.generated);
        let rate = match (l.generated, previous) {
            (Some((n, _)), Some((m, _))) if secs > 0.0 => format!("{:.1}", (n - m).max(0.0) / secs),
            _ => dash(),
        };
        let average = match l.generated {
            Some((n, s)) if s > 0.0 => format!("{:.1}", n / s),
            _ => dash(),
        };
        let total = l.generated.map_or_else(dash, |(n, _)| format!("{n:.0}"));
        out += &format!(
            "{:<30} {:<16} {req:>10} {rate:>9} {average:>9} {total:>10}\n",
            clip(&l.name, 30),
            clip(&l.state, 16)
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
        let lines = top_lines(&sample(&server::running_now(), false, true));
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
    let done = if load { router::load(&r.base, &r.api_key, id) } else { router::unload(&r.base, &r.api_key, id) };
    done.map_err(|e| format!("{}: {e}", r.info.alias))?;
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

/// How a running server was started, to start it again: its profile (a router), or its model
/// with the preset whose alias it has (the run file doesn't name the preset: the one in use
/// wins among those with that alias).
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
    let current = preset::preset_name(state, &path);
    let same_alias = |name: &String| preset::get_named(state, &path, name).get("alias") == Some(&r.info.alias);
    let names = preset::preset_names(state, &path);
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

/// A Prometheus label value: \ " and line breaks escaped.
fn label(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

/// `corral status --prom`: every local server in the Prometheus text format, for a scraper
/// (node_exporter's textfile collector, or a script behind a web server).
pub(crate) fn prom_text(rows: &[Live]) -> String {
    let mut out = String::new();
    let mut family = |name: &str, kind: &str, help: &str, samples: Vec<(String, f64)>| {
        out += &format!("# HELP {name} {help}\n# TYPE {name} {kind}\n");
        for (labels, v) in samples {
            out += &format!("{name}{{{labels}}} {v}\n");
        }
    };
    let server = |r: &Live| format!("alias=\"{}\",url=\"{}\"", label(&r.name), label(&r.url));
    let model = |r: &Live, m: &router::Status| format!("{},model=\"{}\"", server(r), label(&m.id));
    family(
        "corral_server_up",
        "gauge",
        "1 when the server answers its health check as ready.",
        rows.iter().map(|r| (format!("{},router=\"{}\"", server(r), r.router), f64::from(r.health == "ok"))).collect(),
    );
    family(
        "corral_server_start_time_seconds",
        "gauge",
        "When the server started (unix time).",
        rows.iter().map(|r| (server(r), r.started as f64)).collect(),
    );
    // llama-server's own counters: a single server's, and each loaded model's of a router
    let mut from_prom: Vec<(String, &BTreeMap<String, f64>)> = vec![];
    for r in rows {
        if !r.prom.is_empty() {
            from_prom.push((server(r), &r.prom));
        }
        for m in r.models.iter().filter(|m| !m.prom.is_empty()) {
            from_prom.push((model(r, m), &m.prom));
        }
    }
    let metrics = [
        ("requests_processing", "corral_requests_processing", "gauge", "Requests being processed."),
        ("requests_deferred", "corral_requests_deferred", "gauge", "Requests waiting for a free slot."),
        ("prompt_tokens_total", "corral_prompt_tokens_total", "counter", "Prompt tokens processed."),
        ("tokens_predicted_total", "corral_tokens_predicted_total", "counter", "Tokens generated."),
        (
            "tokens_predicted_seconds_total",
            "corral_tokens_predicted_seconds_total",
            "counter",
            "Seconds spent generating tokens.",
        ),
    ];
    for (key, name, kind, help) in metrics {
        let samples: Vec<(String, f64)> =
            from_prom.iter().filter_map(|(l, p)| p.get(key).map(|v| (l.clone(), *v))).collect();
        if !samples.is_empty() {
            family(name, kind, help, samples);
        }
    }
    let states: Vec<(String, f64)> = rows
        .iter()
        .flat_map(|r| r.models.iter().map(move |m| (r, m)))
        .map(|(r, m)| {
            let state = if m.failed { "failed" } else { m.state.as_str() };
            (format!("{},state=\"{}\"", model(r, m), label(state)), 1.0)
        })
        .collect();
    if !states.is_empty() {
        family("corral_router_model_state", "gauge", "A router model's state (the label), always 1.", states);
    }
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

// the Task Scheduler (Windows); the Startup folder held the services before

/// A text for the task's XML.
#[cfg(any(windows, test))]
fn xml_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// Words for cmd.exe: between double quotes it takes every character as it is, except % (doubled
/// in a script). None: a word with a " (cmd.exe can't quote it).
#[cfg(any(windows, test))]
fn cmd_words(cmd: &[String]) -> Option<Vec<String>> {
    let quote =
        |s: &str| (!s.contains('"')).then(|| format!("\"{}\"", s.replace('%', "%%").replace(['\r', '\n'], " ")));
    cmd.iter().map(|w| quote(w)).collect()
}

/// The script a service's task runs: `cmd` (corral start … --foreground) with the data in `home`;
/// a crash (an exit other than 0) starts it again, 3 times at most, a minute apart: the Task
/// Scheduler's own "restart on failure" only covers a task that couldn't start. None: a word
/// with a ".
#[cfg(any(windows, test))]
pub fn task_script(cmd: &[String], home: &Path) -> Option<String> {
    let words = cmd_words(cmd)?;
    let home = cmd_words(&[format!("CORRAL_HOME={}", ps(home))])?.remove(0);
    let lines = [
        "@echo off".to_string(),
        tr!(
            "rem written by `corral service install`, run by the Task Scheduler; `corral service remove` removes it",
            "rem scritto da `corral service install`, eseguito dall'Utilità di pianificazione; si toglie con `corral service remove`"
        )
        .into(),
        "chcp 65001 > nul".into(), // the lines below are UTF-8 (a path with accents)
        format!("set {home}"),
        "set tries=0".into(),
        ":again".into(),
        words.join(" "),
        "if not errorlevel 1 exit /b 0".into(),
        "set /a tries+=1".into(),
        "if %tries% geq 4 exit /b 1".into(),
        tr!("rem a minute, then again", "rem un minuto, poi di nuovo").into(),
        "ping -n 61 127.0.0.1 > nul".into(),
        "goto again".into(),
    ];
    Some(lines.join("\r\n") + "\r\n")
}

/// The Task Scheduler's task (its XML) that runs `script` when `user` logs in: in no window when
/// `headless` (conhost --headless, Windows 10 1809 and later), with no time limit, on battery too,
/// at normal priority, restarted 3 times a minute apart if it can't start. cmd.exe runs the script
/// by its name from its folder: conhost passes its words on without their quotes, so a path with
/// a space would break (a service's name never has one).
#[cfg(any(windows, test))]
pub fn task_xml(description: &str, script: &Path, user: &str, headless: bool) -> String {
    let cmd_exe = r"%SystemRoot%\System32\cmd.exe";
    let run = format!("/d /c {}", fname(&ps(script)));
    let (command, arguments) = if headless {
        (r"%SystemRoot%\System32\conhost.exe".to_string(), format!("--headless {cmd_exe} {run}"))
    } else {
        (cmd_exe.to_string(), run)
    };
    let workdir = script.parent().map(ps).unwrap_or_default();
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
        format!("      <Command>{}</Command>", xml_text(&command)),
        format!("      <Arguments>{}</Arguments>", xml_text(&arguments)),
        format!("      <WorkingDirectory>{}</WorkingDirectory>", xml_text(&workdir)),
        "    </Exec>".into(),
        "  </Actions>".into(),
        "</Task>".into(),
    ];
    lines.join("\r\n") + "\r\n"
}

/// The task's name in the Task Scheduler: in a folder of Corral's own.
#[cfg(windows)]
fn task_name(name: &str) -> String {
    format!(r"Corral\{name}")
}

/// Where the tasks' scripts live (one per service: how `list` finds them).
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

/// The Startup folder, where an older Corral put its services (a script that didn't restart).
#[cfg(windows)]
fn startup_dir() -> PathBuf {
    if cfg!(test) {
        return home().join("Startup"); // the tests never touch the user's services
    }
    let appdata = env::var_os("APPDATA").map(PathBuf::from);
    let appdata = appdata.unwrap_or_else(|| home().join("AppData").join("Roaming"));
    appdata.join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Startup")
}

#[cfg(windows)]
fn install_service(name: &str, description: &str, cmd: &[String]) -> Result<(), String> {
    let Some(script) = task_script(cmd, &BASE) else {
        return Err(tr!(
            "a name with \" can't go in a service: rename the preset or the model",
            "un nome con \" non può stare in un servizio: rinomina il preset o il modello"
        )
        .into());
    };
    let dir = task_dir();
    let file = dir.join(format!("{name}.cmd"));
    let err = |e: io::Error| format!("{}: {e}", file.display());
    fs::create_dir_all(&dir).map_err(err)?;
    if file.exists() {
        stop_task(name); // installed again: the running one goes first (cmd.exe reads the script as it runs)
    }
    fs::write(&file, script).map_err(err)?;
    let user = match (env::var("USERDOMAIN"), env::var("USERNAME")) {
        (Ok(domain), Ok(user)) if !domain.is_empty() => format!(r"{domain}\{user}"),
        (_, Ok(user)) => user,
        _ => return Err(tr!("who is the user? USERNAME isn't set", "chi è l'utente? USERNAME non c'è").into()),
    };
    let system = env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let headless = system.join("System32").join("conhost.exe").is_file();
    let xml = task_xml(description, &file, &user, headless);
    // schtasks reads the XML as UTF-16, as the Task Scheduler writes it
    let xml_file = dir.join(format!("{name}.xml"));
    let utf16: Vec<u8> = [0xFEFFu16].into_iter().chain(xml.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    fs::write(&xml_file, utf16).map_err(|e| format!("{}: {e}", xml_file.display()))?;
    let task = task_name(name);
    let created = schtasks(&["/Create", "/TN", &task, "/XML", &ps(&xml_file), "/F"]);
    let _ = fs::remove_file(&xml_file);
    created?;
    println!("{} {}", tr!("written", "scritto"), file.display());
    // an older Corral's Startup script for the same service: the task takes its place
    let old = startup_dir().join(format!("{name}.cmd"));
    if old.is_file() && fs::remove_file(&old).is_ok() {
        println!("{} {}", tr!("removed the old", "tolto il vecchio"), old.display());
    }
    schtasks(&["/Run", "/TN", &task])?; // started now too, as on the other systems
    let logs = logs().display().to_string();
    println!(
        "{}",
        trf!(
            "active: a Task Scheduler task ({task}) starts it when you log in, without a window, and again \
             if it crashes (3 times, a minute apart) · the server's log in {logs}",
            "attivo: un'attività dell'Utilità di pianificazione ({task}) lo avvia quando accedi, senza finestra, \
             e lo riavvia se cade (3 volte, a un minuto l'una dall'altra) · log del server in {logs}"
        )
    );
    Ok(())
}

/// Stop a service's task and its server. `schtasks /End` ends only the task's own process (conhost):
/// cmd.exe running the script, corral and llama-server under it, go with taskkill /T.
#[cfg(windows)]
fn stop_task(name: &str) {
    let _ = schtasks(&["/End", "/TN", &task_name(name)]);
    if cfg!(test) {
        return;
    }
    // the script's name alone on cmd.exe's command line (see `task_xml`); names are [a-z0-9-]
    let find = format!(
        "Get-CimInstance Win32_Process | Where-Object {{ $_.Name -eq 'cmd.exe' -and \
         ($_.CommandLine -split '\\s+') -contains '{name}.cmd' }} | \
         ForEach-Object {{ taskkill.exe /F /T /PID $_.ProcessId | Out-Null }}"
    );
    let mut query = Command::new("powershell");
    query.args(["-NoProfile", "-NonInteractive", "-Command", &find]);
    let _ = capture(&mut query, Duration::from_secs(60));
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
    let tasks = service_files(&task_dir(), ".cmd");
    let old = service_files(&startup_dir(), ".cmd");
    if tasks.is_empty() && old.is_empty() {
        println!("{}", tr!("no Corral services", "nessun servizio di Corral"));
    }
    for name in tasks {
        println!("{name:<32} {}", task_state(&name));
    }
    for name in old {
        println!(
            "{name:<32} {}",
            tr!(
                "Startup folder (old kind: `corral service install` again moves it to the Task Scheduler)",
                "cartella Esecuzione automatica (vecchio tipo: un nuovo `corral service install` lo sposta \
                 nell'Utilità di pianificazione)"
            )
        );
    }
    Ok(())
}

#[cfg(windows)]
fn remove_service(name: &str) -> Result<(), String> {
    let script = task_dir().join(format!("{name}.cmd"));
    let old = startup_dir().join(format!("{name}.cmd"));
    if !script.exists() && !old.exists() {
        return Err(trf!(
            "no service {name} (corral service list shows them)",
            "nessun servizio {name} (corral service list li elenca)"
        ));
    }
    if script.exists() {
        stop_task(name);
        schtasks(&["/Delete", "/TN", &task_name(name), "/F"])?;
        fs::remove_file(&script).map_err(|e| format!("{}: {e}", script.display()))?;
        if service_files(&task_dir(), ".cmd").is_empty() && !cfg!(test) {
            // the last one: Corral's folder in the Task Scheduler goes too (schtasks can't do it)
            let rmdir = "$s = New-Object -ComObject Schedule.Service; $s.Connect(); $s.GetFolder('\\').DeleteFolder('Corral', 0)";
            let _ = capture(
                Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", rmdir]),
                Duration::from_secs(30),
            );
        }
    }
    if old.exists() {
        fs::remove_file(&old).map_err(|e| format!("{}: {e}", old.display()))?;
        println!(
            "{}",
            tr!(
                "a server the old Startup script started keeps running until you close its window (or corral stop)",
                "un server avviato dal vecchio script di Esecuzione automatica resta attivo finché non chiudi la sua \
                 finestra (o corral stop)"
            )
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
mod tests {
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

        // Windows: the task's script, % doubled and every word quoted (& and spaces are plain text there)
        let mut cmd = words(r"C:\corral.exe start x --preset 100% --foreground");
        cmd[2] = r"C:\Modelli & co\qwen.gguf".into();
        let script = task_script(&cmd, Path::new(r"C:\Dati è")).unwrap();
        assert!(script.contains(
            "\r\n\"C:\\corral.exe\" \"start\" \"C:\\Modelli & co\\qwen.gguf\" \"--preset\" \"100%%\" \"--foreground\"\r\n"
        ));
        assert!(script.contains("\r\nset \"CORRAL_HOME=C:\\Dati è\"\r\n"));
        assert!(script.contains("\r\nif %tries% geq 4 exit /b 1\r\n") && script.ends_with("goto again\r\n"));
        cmd[2] = "a\"b".into();
        assert_eq!(task_script(&cmd, Path::new("C:\\")), None);
    }

    #[test]
    fn task_scheduler_xml() {
        let script = Path::new(r"C:\Users\me\.corral\services\corral-qwen.cmd");
        let xml = task_xml("qwen <fast> & co", script, r"PC\me", true);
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
            r"      <Command>%SystemRoot%\System32\conhost.exe</Command>",
            r"      <Arguments>--headless %SystemRoot%\System32\cmd.exe /d /c corral-qwen.cmd</Arguments>",
            r"      <WorkingDirectory>C:\Users\me\.corral\services</WorkingDirectory>",
            "    </Exec>",
            "  </Actions>",
            "</Task>",
        ];
        assert_eq!(xml, expected.join("\r\n") + "\r\n");
        // without conhost --headless: cmd.exe itself (a window)
        let windowed = task_xml("q", script, "me", false);
        assert!(windowed.contains(r"<Command>%SystemRoot%\System32\cmd.exe</Command>"));
        assert!(windowed.contains("<Arguments>/d /c corral-qwen.cmd</Arguments>"));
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

    /// Windows: the task's script in the data folder (schtasks left alone in the tests), and an old
    /// Startup script of the same service moved out of the way.
    #[cfg(windows)]
    #[test]
    fn windows_services() {
        let dir = std::env::temp_dir().join(format!("corral-service-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let model = dir.join("Servizio-Q4_K_M.gguf");
        fs::write(&model, "gguf").unwrap();
        fs::create_dir_all(startup_dir()).unwrap();
        let old = startup_dir().join("corral-servizio.cmd");
        fs::write(&old, "@echo off").unwrap();
        let ok = Some(ExitCode::SUCCESS);
        assert_eq!(run(&["service".into(), "list".into()]), ok);
        assert_eq!(run(&["service".into(), "install".into(), ps(&model)]), ok);
        let script = task_dir().join("corral-servizio.cmd");
        let text = fs::read_to_string(&script).unwrap();
        assert!(text.contains(&format!("\"{}\" \"--foreground\"", ps(&model))), "{text}");
        assert!(!old.exists() && !task_dir().join("corral-servizio.xml").exists());
        assert_eq!(run(&["service".into(), "remove".into(), "servizio".into()]), ok);
        assert!(!script.exists());
        // an old Startup script alone is removed too
        fs::write(&old, "@echo off").unwrap();
        assert_eq!(run(&["service".into(), "remove".into(), "corral-servizio.cmd".into()]), ok);
        assert!(!old.exists());
        assert_eq!(run(&["service".into(), "remove".into(), "servizio".into()]), Some(ExitCode::FAILURE));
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

    fn status(id: &str, state: &str, prom: &[(&str, f64)]) -> router::Status {
        router::Status {
            id: id.into(),
            state: state.into(),
            prom: prom.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            ..Default::default()
        }
    }

    /// A single server and a router with two models, as `sample` would see them.
    fn rows() -> Vec<Live> {
        let single = Live {
            pid: 101,
            name: "qwen3-8b".into(),
            url: "http://127.0.0.1:8080".into(),
            model: "/m/qwen3-8b.gguf".into(),
            started: unix_now() - 125,
            health: "ok",
            vram: Some(5222),
            prom: [
                ("requests_processing", 1.0),
                ("tokens_predicted_total", 400.0),
                ("tokens_predicted_seconds_total", 10.0),
            ]
            .iter()
            .map(|(k, v)| (k.to_string(), *v))
            .collect(),
            ..Live::default()
        };
        let mut coder = status("coder", "loaded", &[("requests_processing", 2.0), ("requests_deferred", 1.0)]);
        // what the router measured: 3 GiB of weights on a GPU, 1 GiB of context
        let device = router::DeviceUse { model: 3 << 30, context: 1 << 30, ..Default::default() };
        let effective = router::MemoryUse { devices: vec![device], ..Default::default() };
        coder.memory = Some(router::Memory { effective: Some(effective), ..Default::default() });
        let mut failed = status("emb", "unloaded", &[]);
        (failed.failed, failed.exit) = (true, Some(1));
        let router = Live {
            pid: 202,
            name: "lavoro \"A\"".into(),
            url: "http://127.0.0.1:8081".into(),
            router: true,
            model: "2 modelli".into(),
            started: unix_now() - 7_500,
            health: "ok",
            models: vec![coder, failed],
            ..Live::default()
        };
        vec![single, router]
    }

    #[test]
    fn ps_and_top_tables() {
        let table = ps_table(&rows());
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 5, "{table}");
        assert!(lines[0].starts_with("PID      NOME") && lines[0].ends_with("VRAM"));
        assert!(
            lines[1].starts_with("101      qwen3-8b") && lines[1].contains("pronto") && lines[1].ends_with("5.1 GiB")
        );
        assert!(lines[1].contains(" 2m "));
        assert!(lines[2].contains("lavoro \"A\" (router)") && lines[2].ends_with("n/d") && lines[2].contains("2h05"));
        assert!(lines[3].trim().starts_with("· coder                    caricato") && lines[3].ends_with(" 4.0 GiB"));
        assert!(lines[4].ends_with("· emb                      fallito (codice 1)"));

        let v = ps_json(&rows());
        assert_eq!(v["servers"][0]["vram_mib"], 5222);
        assert_eq!(v["servers"][1]["models"][0]["memory_bytes"], 4u64 << 30);
        assert_eq!(v["servers"][1]["vram_mib"], Value::Null);
        assert_eq!(
            v["servers"][1]["models"][1],
            json!({"id": "emb", "state": "unloaded", "failed": true, "exit_code": 1, "memory_bytes": null})
        );
        assert!(v["servers"][0]["uptime"].as_u64().is_some_and(|u| u >= 125));

        let now = top_lines(&rows());
        assert_eq!(now.len(), 4);
        // a second look 2 s later: 100 more tokens generated
        let mut later = now.clone();
        later[0].generated = Some((600.0, 14.0));
        let table = top_table(&later, &now, 2.0);
        let lines: Vec<&str> = table.lines().collect();
        assert!(lines[0].starts_with("NOME") && lines[0].ends_with("GENERATI"));
        fn cols(l: &str) -> Vec<&str> {
            l.split_whitespace().rev().take(4).collect()
        }
        assert_eq!(cols(lines[1]), ["600", "42.9", "100.0", "1"]); // generated, average, now, requests
        assert_eq!(cols(lines[2]), ["—", "—", "—", "—"]); // a router has no /metrics of its own
        assert_eq!(cols(lines[3]), ["—", "—", "—", "2+1"]); // running + waiting
        assert!(lines[4].contains("· emb") && lines[4].contains("fallito"));
        // the first look: no "now" yet
        assert_eq!(cols(top_table(&now, &[], 0.0).lines().nth(1).unwrap()), ["400", "40.0", "—", "1"]);
    }

    #[test]
    fn status_lists_router_models() {
        let servers = [run_file(101, "qwen3-8b", 8080, false), run_file(202, "lavoro", 8081, true)];
        let table = status_table(&servers, &rows());
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 5, "{table}");
        assert!(lines[1].starts_with("101      qwen3-8b") && lines[1].ends_with("qwen.gguf"));
        assert_eq!(lines[3].trim(), format!("· coder{}caricato", " ".repeat(43)), "{table}");
    }

    #[test]
    fn prometheus_text() {
        let mut r = rows();
        r[0].started = 1_700_000_000;
        r[1].started = 1_700_000_100;
        r[1].health = "loading";
        let expected = [
            "# HELP corral_server_up 1 when the server answers its health check as ready.",
            "# TYPE corral_server_up gauge",
            r#"corral_server_up{alias="qwen3-8b",url="http://127.0.0.1:8080",router="false"} 1"#,
            r#"corral_server_up{alias="lavoro \"A\"",url="http://127.0.0.1:8081",router="true"} 0"#,
            "# HELP corral_server_start_time_seconds When the server started (unix time).",
            "# TYPE corral_server_start_time_seconds gauge",
            r#"corral_server_start_time_seconds{alias="qwen3-8b",url="http://127.0.0.1:8080"} 1700000000"#,
            r#"corral_server_start_time_seconds{alias="lavoro \"A\"",url="http://127.0.0.1:8081"} 1700000100"#,
            "# HELP corral_requests_processing Requests being processed.",
            "# TYPE corral_requests_processing gauge",
            r#"corral_requests_processing{alias="qwen3-8b",url="http://127.0.0.1:8080"} 1"#,
            r#"corral_requests_processing{alias="lavoro \"A\"",url="http://127.0.0.1:8081",model="coder"} 2"#,
            "# HELP corral_requests_deferred Requests waiting for a free slot.",
            "# TYPE corral_requests_deferred gauge",
            r#"corral_requests_deferred{alias="lavoro \"A\"",url="http://127.0.0.1:8081",model="coder"} 1"#,
            "# HELP corral_tokens_predicted_total Tokens generated.",
            "# TYPE corral_tokens_predicted_total counter",
            r#"corral_tokens_predicted_total{alias="qwen3-8b",url="http://127.0.0.1:8080"} 400"#,
            "# HELP corral_tokens_predicted_seconds_total Seconds spent generating tokens.",
            "# TYPE corral_tokens_predicted_seconds_total counter",
            r#"corral_tokens_predicted_seconds_total{alias="qwen3-8b",url="http://127.0.0.1:8080"} 10"#,
            "# HELP corral_router_model_state A router model's state (the label), always 1.",
            "# TYPE corral_router_model_state gauge",
            r#"corral_router_model_state{alias="lavoro \"A\"",url="http://127.0.0.1:8081",model="coder",state="loaded"} 1"#,
            r#"corral_router_model_state{alias="lavoro \"A\"",url="http://127.0.0.1:8081",model="emb",state="failed"} 1"#,
        ];
        assert_eq!(prom_text(&r), expected.join("\n") + "\n");
        assert_eq!(label("a\\b\"c\nd"), "a\\\\b\\\"c\\nd");
        // no servers: the families with nothing in them still say what they are
        assert!(prom_text(&[]).starts_with("# HELP corral_server_up"));
    }
}
