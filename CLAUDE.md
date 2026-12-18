# Corral — note per Claude

TUI a schermo intero (ratatui) + comandi CLI, in Rust, per gestire llama.cpp in locale: installazioni,
modelli GGUF da Hugging Face, preset di `llama-server`, dashboard, router multi-modello, agent/ricette,
news, servizi, host remoti via ssh, RPC su più computer. Documentazione utente: `README.md` / `README.it.md`.

## Struttura
- `src/*.rs`: logica pura, niente disegno su terminale (installs, hub, models, preset, server, dashboard,
  router, agent, arena, remote, bench, tune, news, gpu, help, cli).
- `src/fleet.rs` + `src/fleet/`: tutto ciò che gira in un `Fleet` (`snapshot` per frame senza I/O, `probe` per
  la CLI); `supervise`/`sse`/`policy` tengono i router (eventi `/models/sse`, regole pin/ttl), `planner` (ci
  sta? cosa scaricare), `alerts` (`events.jsonl`), `history` (`history/`). L'API è nel doc in cima a fleet.rs.
- `src/models.rs` + `src/models/`: `disk` (spazio, copie, hard link, non usati), `draft` (draft compatibili,
  `--spec-type`).
- `src/tui/`: le schermate; chiamano la logica e la disegnano (`tui/mod.rs` spiega come aggiungere una
  schermata e in cima ha la **mappa dei tasti**: rispettarla). `control.rs` sala controllo (ex «server
  attivi», `dashboard::Servers` è un alias), `view.rs` vista server condivisa (dashboard singola e router,
  `[ ]`), `disk.rs`, `arena.rs`; `config.rs` ha anche `ApiKeys`.
- `src/common/`: condiviso (paths, state, http, process, host, style, text) — `use crate::common::*`.
- Test: `src/tests.rs` (logica), `src/tui/tests.rs` (schermate su `TestBackend`), `src/fake.rs` (finto web,
  finto llama.cpp, ssh, host e router), più moduli `tests` in molti file. I finti girano su ogni OS: su Windows
  `examples/fake_tool.rs` fa le veci degli script `#!/bin/sh` (lo compila `cargo test`, non
  `cargo test --bin corral`); i finti host vogliono lo `sh` di Git for Windows.

## Convenzioni
- Ogni testo è bilingue nel punto d'uso: `tr!("Start", "Avvia")`, `trf!("{n} models", "{n} modelli")`,
  tabelle come `[en, it]` lette con `lang::pick`. I test girano in italiano.
- Ogni modifica visibile va in **entrambi** i changelog (`CHANGELOG.md` e `CHANGELOG.it.md`, stesse versioni e
  date): sono compilati nel binario e mostrati nelle news.
- Il JSON di `status --json` / `models --json` è un'interfaccia verso gli altri computer: non cambiarlo alla
  leggera (solo campi aggiunti). Anche `ps --json` (`Fleet::json`) e i nomi delle metriche di `status --prom`
  sono documentati nel README.
- Numeri non noti: `None` → «n/d», mai 0; la memoria dice la sua fonte (`MemSource`).
- Server: un Corral ferma all'uscita solo quelli suoi (`RunFile.owner`) non tenuti (`keep`); pid verificati con
  il mark di avvio del processo; gli stop voluti scrivono `run/<pid>.stop` (non sono crash). `state.json` si
  salva con fusione a 3 vie sotto lock: chi salva uno `State` costruito senza caricarlo sovrascrive.
- Servizio Windows: l'attività avvia `corral.exe --home DIR start … --foreground --service corral-NOME` (niente
  .cmd né conhost: Defender aveva messo in quarantena quel design); i tentativi dopo un crash li fa
  `cli::service_loop`. Mai provato con una vera attività pianificata: su questa macchina non eseguire
  `service install` né `schtasks /Create|/Run` (decisione dell'utente); nei test schtasks non fa nulla.
- MSRV: Rust 1.88 (`rust-version` in Cargo.toml), edition 2024. `rustfmt.toml`: max_width 120.
- Copertura righe ≥ 85% in CI (`cargo llvm-cov --ignore-filename-regex 'fake(_tool)?\.rs'`).
- Test in parallelo su risorse finte condivise: chi avvia server tiene `fake::shared_servers()` **prima** di
  avviarli (un test che adotta «tutti i server rimasti» prende `fake::all_servers()` esclusivo); chi installa
  la build finta b9999 prende `tui::tests::release_turn()`, chi importa la cartella del finto llama.cpp
  `import_turn()`. In test la cronologia delle installazioni è per thread. Corse viste: tenerne conto.
- Isolamento per nome (la cartella dati dei test è una sola): le guardie `Stop` dei test CLI fermano **ogni**
  server con quell'alias, quindi alias e nomi di profilo unici per test (es. `squadra-mm`, non `squadra`);
  nomi di modello che non siano parte di altri (`Cli-Q4` trovava anche `CrashCli-Q4_K_M.gguf`, ora `Crasher-…`).
  Chi installa b9999 toglie ogni `rel-b9999-*` all'inizio e alla fine; chi cerca il suo modello in elenchi
  lunghi (gli altri test aggiungono decine di modelli) filtra prima di selezionare, e clicca la sua riga, non
  il primo testo uguale sullo schermo.

## Comandi (gli stessi controlli della CI)
```sh
cargo build --locked
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
./run.sh            # build release se i sorgenti sono cambiati, poi avvia con i dati in questa cartella
```
Dati runtime (`models/`, `installs/`, `state.json`, …) finiscono nella cartella del repo con `run.sh`: sono in `.gitignore`.

## Ambiente Windows di questa macchina
- Rust via rustup in `%USERPROFILE%\.cargo\bin` (toolchain `stable-x86_64-pc-windows-msvc`), MSVC di VS 2022
  Community + Windows SDK 10.0.26100. In una shell aperta prima dell'installazione `cargo` può mancare dal
  PATH: `export PATH="$HOME/.cargo/bin:$PATH"`.
- Se il Windows SDK manca, rustc non trova MSVC e usa il `link.exe` di Git (`C:\Program Files\Git\usr\bin`),
  con l'errore «link: extra operand»: la causa è l'SDK, non il PATH.
- Il locale di sistema è italiano (`LANG=it_IT.UTF-8`): l'output è in italiano. Per riprodurre lo smoke test
  della CI (`.github/workflows/ci.yml`), che si aspetta l'inglese, usare `CORRAL_LANG=en`.
- Su Windows girano quasi tutti i test: restano `cfg(unix)` solo segnali (SIGINT/TERM), permessi 0600/0700 e
  reaping degli zombie. `bash /c/Users/Riccardo/corral-qa/check-all.sh <worktree>` aggiunge clippy Linux/macOS
  (zig) e la build dei test Linux.
