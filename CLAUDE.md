# Corral — note per Claude

TUI a schermo intero (ratatui) + comandi CLI, in Rust, per gestire llama.cpp in locale: installazioni,
modelli GGUF da Hugging Face, preset di `llama-server`, dashboard, router multi-modello, agent/ricette,
news, servizi, host remoti via ssh, RPC su più computer. Documentazione utente: `README.md` / `README.it.md`.

## Struttura
- `src/*.rs`: logica pura, niente disegno su terminale (installs, hub, models, preset, server, dashboard,
  router, agent, remote, bench, tune, news, gpu, help, cli).
- `src/tui/`: le schermate; chiamano la logica e la disegnano (`tui/mod.rs` spiega come aggiungere una schermata).
- `src/common/`: condiviso (paths, state, http, process, host, style, text) — `use crate::common::*`.
- Test: `src/tests.rs` (logica), `src/tui/tests.rs` (schermate su `TestBackend`), `src/fake.rs` (finto web,
  finto llama.cpp e ssh — questi ultimi solo Unix), più moduli `tests` in `cli.rs` e `server.rs`.

## Convenzioni
- Ogni testo è bilingue nel punto d'uso: `tr!("Start", "Avvia")`, `trf!("{n} models", "{n} modelli")`,
  tabelle come `[en, it]` lette con `lang::pick`. I test girano in italiano.
- Ogni modifica visibile va in **entrambi** i changelog (`CHANGELOG.md` e `CHANGELOG.it.md`, stesse versioni e
  date): sono compilati nel binario e mostrati nelle news.
- Il JSON di `status --json` / `models --json` è un'interfaccia verso gli altri computer: non cambiarlo alla leggera.
- MSRV: Rust 1.88 (`rust-version` in Cargo.toml), edition 2024. `rustfmt.toml`: max_width 120.
- Copertura righe ≥ 85% in CI (`cargo llvm-cov --ignore-filename-regex 'fake\.rs'`).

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
- Su Windows girano meno test che su Linux/macOS (quelli con il finto llama.cpp/ssh sono `cfg(unix)`).
