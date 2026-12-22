//! Corral: installs llama.cpp (prebuilt releases or source builds with
//! Vulkan/CUDA/Metal/CPU/custom flags), finds and downloads GGUF models from Hugging
//! Face, keeps per-model presets of llama-server parameters and launches the server
//! under the live dashboard: one model, or several behind one endpoint (router mode),
//! with recipes and client configs for agents, and a news feed. Other computers' Corral are
//! reached over ssh, their servers through tunnels.

macro_rules! re {
    ($s:expr) => {
        std::sync::LazyLock::new(|| regex::Regex::new($s).unwrap())
    };
}

/// A fixed text in both languages: `tr!("Start", "Avvia")` (see `lang`).
macro_rules! tr {
    ($en:literal, $it:literal) => {
        if crate::lang::italian() { $it } else { $en }
    };
}

/// A text with values in it, in both languages: `trf!("{n} models", "{n} modelli")`.
macro_rules! trf {
    ($en:literal, $it:literal $(, $arg:expr)* $(,)?) => {
        if crate::lang::italian() { format!($it $(, $arg)*) } else { format!($en $(, $arg)*) }
    };
}

mod agent;
mod arena;
mod bench;
mod cli;
mod common;
mod dashboard;
#[cfg(test)]
mod fake;
mod fleet;
mod gpu;
mod help;
mod hub;
mod installs;
mod lang;
mod models;
mod news;
mod preset;
mod remote;
mod router;
mod server;
#[cfg(test)]
mod tests;
mod tui;
mod tune;

use std::fs;
use std::io::{IsTerminal, Write};
use std::process::ExitCode;

const HELP_EN: &str = "\
Corral: installs llama.cpp (prebuilt releases or source builds with
Vulkan/CUDA/Metal/CPU/custom flags), finds and downloads GGUF models from Hugging Face,
keeps each model's presets of llama-server parameters and starts the server
under a live dashboard: one model, or several behind one endpoint (router),
with recipes and client configs (OpenCode, Qwen Code, Open WebUI, Continue,
Cline/Roo, aider, Python, environment variables) and AI news. Also: the arena
(one prompt to 2-4 running models, the answers side by side), benchmarks compared
by quantization and preset, the disk the models take (D in the models list),
llama.cpp updates with a way back to the previous install (installs: u, z).
Other computers' servers come in over SSH, through a tunnel (menu › remote hosts).
Full-screen interface: keyboard and mouse.

usage: corral [--home DIR] [-y]          full-screen interface
       corral [--home DIR] <command> …  commands without the interface (list below)
  --home DIR      the data folder, instead of $CORRAL_HOME (first, before the rest;
                  what a Windows service's task passes)
  -y, --yes       start the last model right away (active install + its preset)
  -V, --version   the version
  -h, --help      this help

data: $CORRAL_HOME (default ~/.corral; if only ~/.llama-manager exists, that one,
      $LLAMA_MANAGER_HOME works too): state.json · installs/ · models/ · logs/
      · routers/ (INI presets of the multi-model profiles) · export/ (client configs,
      the arena's answers) · run/ (the running servers) · history/ and events.jsonl
      (each model's statistics, the alerts)
language: English, or Italian with CORRAL_LANG=it (or an Italian system locale)
colours: NO_COLOR=1 turns them off; COLORTERM=truecolor forces 24-bit colour
gated repos on Hugging Face: a token in $HF_TOKEN or through `hf auth login`";

const HELP_IT: &str = "\
Corral: installa llama.cpp (release precompilate o build da sorgente con
Vulkan/CUDA/Metal/CPU/flag custom), cerca e scarica modelli GGUF da Hugging Face,
tiene i preset di parametri llama-server di ogni modello e avvia il server
sotto una dashboard live: un modello, o più modelli su un solo endpoint (router),
con ricette e config per i client (OpenCode, Qwen Code, Open WebUI, Continue,
Cline/Roo, aider, Python, variabili d'ambiente) e le news del mondo IA. Inoltre:
l'arena (un prompt a 2-4 modelli attivi, le risposte affiancate), i benchmark a
confronto per quantizzazione e preset, il disco occupato dai modelli (D nell'elenco
dei modelli), gli aggiornamenti di llama.cpp con il ritorno all'installazione
precedente (installazioni: u, z).
I server di altri computer arrivano via SSH, con un tunnel (menu › host remoti).
Interfaccia a schermo intero: tastiera e mouse.

uso: corral [--home DIR] [-y]            interfaccia a schermo intero
     corral [--home DIR] <comando> …    comandi senza interfaccia (elenco sotto)
  --home DIR      la cartella dei dati, al posto di $CORRAL_HOME (per prima, prima del
                  resto; la passa l'attività di un servizio Windows)
  -y, --yes       avvia subito l'ultimo modello (installazione attiva + suo preset)
  -V, --version   la versione
  -h, --help      questo aiuto

dati: $CORRAL_HOME (default ~/.corral; se esiste solo ~/.llama-manager usa quella,
      vale anche $LLAMA_MANAGER_HOME): state.json · installs/ · models/ · logs/
      · routers/ (preset INI dei profili multi-modello) · export/ (config dei client,
      le risposte dell'arena) · run/ (i server attivi) · history/ ed events.jsonl
      (le statistiche di ogni modello, gli avvisi)
lingua: inglese, o italiano con CORRAL_LANG=it (o un locale di sistema italiano)
colori: NO_COLOR=1 li spegne; COLORTERM=truecolor forza i colori a 24 bit
repo gated su Hugging Face: token in $HF_TOKEN o via `hf auth login`";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // --home DIR first: the data folder, for a Windows service (a task can't set CORRAL_HOME)
    if args.first().is_some_and(|a| a == "--home") {
        let Some(dir) = args.get(1).cloned() else {
            eprintln!("{}", tr!("--home needs a folder", "--home vuole una cartella"));
            return ExitCode::from(2);
        };
        // SAFETY: the first thing the program does, no other thread yet; BASE reads it later
        unsafe { std::env::set_var("CORRAL_HOME", dir) };
        args.drain(..2);
    }
    if let Some(code) = cli::run(&args) {
        return code;
    }
    if let Some(a) = args.iter().find(|a| !["-y", "--yes"].contains(&a.as_str())) {
        if a == "-V" || a == "--version" {
            println!("corral {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        let help = a == "-h" || a == "--help";
        if !help {
            eprintln!("{}\n", trf!("unknown argument: {a}", "argomento sconosciuto: {a}"));
        }
        println!("{}\n\n{}", lang::pick([HELP_EN, HELP_IT]), cli::help());
        return if help { ExitCode::SUCCESS } else { ExitCode::from(2) };
    }
    if !std::io::stdout().is_terminal() {
        eprintln!(
            "{}",
            tr!(
                "corral is a full-screen interface: start it from a terminal",
                "corral è un'interfaccia a schermo intero: avvialo da un terminale"
            )
        );
        return ExitCode::FAILURE;
    }
    if let Err(e) = fs::create_dir_all(&*common::BASE) {
        eprintln!("{}", trf!("can't create {}: {e}", "impossibile creare {}: {e}", common::BASE.display()));
        return ExitCode::FAILURE;
    }
    common::rotate_logs(50);
    let (state, problem) = common::load_state();
    match tui::run(state, problem, !args.is_empty()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let msg = trf!("unusable terminal: {e}", "terminale non utilizzabile: {e}");
            let _ = writeln!(std::io::stderr(), "{msg}"); // no panic if the tty is gone
            ExitCode::FAILURE
        }
    }
}
