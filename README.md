# Corral

**English** · [Italiano](README.it.md)

A full-screen interface (keyboard and mouse) to run [llama.cpp](https://github.com/ggml-org/llama.cpp)
locally on Linux, macOS and Windows:

- **installs**: prebuilt releases per system and GPU, source builds, imported folders;
- **models**: search and download GGUFs from Hugging Face, suggestions for your hardware, named
  `llama-server` presets for each model (with help for every parameter), memory estimate and benchmark;
- **optimize**: three presets per model (lite, normal, max) sized for this computer's memory with
  llama-fit-params and measured with llama-bench;
- **servers**: one model under a live dashboard (slots, tokens/s, metrics, log), or several models behind
  one endpoint with llama-server's router;
- **agents and flows**: recipes for coding, multi-agent, RAG, vision and an agent in the Web UI, with
  ready configs for OpenCode, Qwen Code and Python and a test of each model;
- **news**: llama.cpp builds, new GGUF models, AI news from RSS feeds, what's new in Corral;
- **from the terminal and as a service**: start, list and stop servers without the interface, and start
  them with the computer, restarted automatically if they crash;
- **remote hosts**: other computers' servers over SSH, linked here through a tunnel: dashboard, test and
  client configs as for a local server;
- **one model across several computers**: other hosts' GPUs lent to llama-server with llama.cpp's RPC,
  through the tunnels.

## Getting started

It needs Rust 1.88 or newer ([rustup.rs](https://rustup.rs)).

```sh
git clone https://github.com/ssaib/corral-cpp.git && cd corral-cpp
./run.sh        # builds when the sources change and starts, with the data in this folder
./run.sh -y     # starts the last model used right away, with its preset
```

Or `cargo build --release` and then `target/release/corral`: the data goes to `~/.corral`, or to the folder
in `$CORRAL_HOME`. `corral --help` sums up the options and environment variables (Hugging Face token, proxy).

Each release on GitHub also has a ready build for Linux (x86_64 and ARM64, static: any distribution), macOS
(Apple Silicon) and Windows (x86_64), each with its sha256; `corral --version` tells which one you have.

## Language and colours

Corral speaks English and Italian: the interface, the commands, the parameter help and the release notes.
It's in Italian with `CORRAL_LANG=it`, or without that variable when the system locale is Italian
(`LC_ALL`, then `LC_MESSAGES`, then `LANG`); in every other case it's in English.

```sh
CORRAL_LANG=it ./run.sh
```

Colours are 24-bit, except on terminals known to lack them (Apple Terminal, the Linux console, rxvt, GNU
screen), which get the nearest of xterm's 256. `COLORTERM=truecolor` forces 24-bit colour (ssh doesn't pass it
on by default); `NO_COLOR=1` turns colours off, and bold, dim and reverse video still mark what's selected.

## Optimize

«optimize» (from the menu, or from a preset's editor) makes three presets of the model for this computer,
which differ in how much memory they use:

| preset | context | KV cache | VRAM |
|---|---|---|---|
| lite | 8k | q8_0 | leaves a quarter of the biggest GPU free (extra layers go to the CPU) |
| normal | up to 32k | f16, or q8_0 if that keeps the whole model on the GPU | 1 GiB margin |
| max | the longest that fits | f16 if everything fits, otherwise q8_0 | 512 MiB margin, physical batch 1024 |

For each one llama-fit-params picks the context and the layers on the GPU (and the MoE experts to keep in
RAM, if any), a second pass tells how much VRAM it takes, and llama-bench measures its speed (pp512:
reading the prompt, tg128: generation). Enter saves the three as the model's «lite», «normal» and «max»
presets and uses the selected one; a starts it right away. The results also go to the benchmark history.

In the preset editor, the box under the table explains the selected parameter; ? opens the full
explanation.

## From the terminal

```sh
corral start qwen3-8b --preset long    # a model (a part of the name will do); waits until it's ready
corral start --profile coding          # a multi-model profile
corral status                          # the running servers (--json for scripts)
corral models                          # the models with their presets, and the profiles
corral stop qwen3                      # by name, port or pid; --all stops them all
corral service install --profile coding   # starts with the computer and again if it crashes
corral service list
corral service remove coding
```

Services use systemd (Linux) and launchd (macOS); on Linux, to start them even with nobody logged in,
run `loginctl enable-linger`. On Windows a service is a script in your Startup folder: the server starts
when you log in, in a minimised window (closing it stops the server), and doesn't restart after a crash. A server started from the terminal shows up in «running servers» in the
next interface you open, and the other way round. The JSON of `status --json` and `models --json` is
the same in both languages: scripts and other computers' Corral read it.

## Over SSH

Corral works inside an SSH session too: copying goes through the terminal (OSC 52), «o» shows the
tunnel to open on your computer (`ssh -L 8080:127.0.0.1:8080 …`), and if the connection drops the servers
keep running: you find them again the next time you open it.

## Remote hosts

«remote hosts» (h in the menu) lists the hosts in `~/.ssh/config` and uses your `ssh`, with its keys,
the agent and ProxyJump. For a host you see its GPUs, running servers, models and profiles:

- enter on a model or a profile starts it on the host and links it here through a tunnel (`ssh -L`):
  the dashboard, the prompt test and the configs exported for OpenCode and Qwen Code use this
  computer's `127.0.0.1`; log and GPUs come over the same connection;
- enter on a running server links it, s stops it on the host;
- o opens the host's Corral in this terminal, to download models or install llama.cpp there;
- u copies this Corral to its `~/.local/bin`, if the host has the same system and processor.

It needs key access, without a password (`ssh-copy-id host`), and a POSIX shell on the host (Linux or
macOS). Quitting Corral only closes the tunnels: the servers stay on the host.

## One model across several computers (RPC)

A model that doesn't fit in your GPUs can also use other computers' ones. In the preset, «other hosts'
GPUs (RPC)» (memory section) picks one or more hosts from `~/.ssh/config`. At launch Corral opens
llama.cpp's RPC server on each of them over ssh (`corral rpc`, listening on the host's `127.0.0.1`
only, because it asks for no password) and passes `--rpc` with the tunnels to llama-server: part of the
layers go to the hosts' GPUs, which the dashboard shows with their names. The first time the weights
travel over the network, then each host keeps them cached (`~/.cache/llama.cpp/rpc`).

- The hosts need Corral (u in the host's screen) with a llama.cpp that has RPC: the releases, or source
  builds from Corral 0.5.0 on. The same version everywhere is best: Corral warns when it differs.
- If a host also has an integrated GPU, Corral lends only the dedicated ones.
- The server lives with its links: from the terminal it needs `corral start … --foreground` (it works as
  a service too), and «keep running on quit» isn't there. If a host goes down, the server doesn't come
  back by itself.

## Data

In the data folder: `state.json` (presets, profiles, settings), `installs/`, `models/`, `logs/`,
`routers/` (the multi-model profiles' INI files), `export/` (the configs saved for clients), `cache/`.

## Development

The code is in three layers: `src/*.rs` is the logic (installs, models, presets, servers and their logs,
router, remote hosts, benchmark, optimize, the commands), with no terminal drawing in it; `src/tui/` holds
the screens, which call that logic and draw what it holds; `src/common/` is what both share (paths, saved
state, HTTP, processes, the palette).

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
cargo llvm-cov --ignore-filename-regex 'fake\.rs' --summary-only   # coverage (cargo install cargo-llvm-cov)
```

The tests touch neither the network nor your data: under `cargo test` the data folder and the home are
temporary folders, every web request goes to a fake local server (Hugging Face, GitHub, RSS feeds) and on
Linux and macOS llama.cpp and ssh are fakes too (`src/fake.rs`): screens, commands, servers, router,
remote hosts and tunnels really run, against those fakes. Screens are tested by drawing them into
ratatui's `TestBackend` with simulated keys and clicks (`src/tui/tests.rs`);
`CORRAL_SHOW=1 cargo test tui:: -- --nocapture --test-threads 1` prints every screen drawn.
With a real llama.cpp and model:
`CORRAL_TEST_BIN=<bin folder> CORRAL_TEST_MODEL=<file.gguf> cargo test real_tune -- --ignored --nocapture`
tries «optimize» for real.

Every text is written in both languages where it's used: `tr!("Start", "Avvia")`, or
`trf!("{n} models", "{n} modelli")` for a text with values in it; tables use `[English, Italian]` pairs
read with `lang::pick` (see `src/lang.rs`). The tests are written against the Italian texts and run in
Italian; one test draws the menu in English.

CI runs the same checks on Linux, macOS and Windows, a build with Rust 1.88, the coverage, which
mustn't drop below 85% of the lines, and `cargo audit` on the dependencies (known vulnerabilities). It
runs on main and on pull requests, not for a change to the README or the licenses alone.
A release is a commit that sets the version in `Cargo.toml` and on top of both changelogs, and a tag
`vX.Y.Z` on it: the Release workflow makes the GitHub release with that version's notes and attaches the
builds.
What's new in each version is in [CHANGELOG.md](CHANGELOG.md) ([in Italian](CHANGELOG.it.md)), which
Corral also shows in the news.

## License

At your option, [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). Unless you state otherwise, any
contribution submitted to this project is licensed under the same two licenses.
