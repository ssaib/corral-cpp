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
- **control room**: everything running at a glance, with a memory map of each GPU and the RAM, a
  router's models loaded, unloaded, pinned or unloaded when idle, the alerts and each model's history;
- **arena and benchmarks**: one prompt to several models side by side, speeds compared across llama.cpp
  builds, quantizations and presets, speculative decoding measured with and without its draft;
- **agents and flows**: recipes for coding, multi-agent, RAG, vision and an agent in the Web UI, with
  ready configs for OpenCode, Qwen Code, Open WebUI, Continue, Cline/Roo Code, aider and Python, an API key
  per client and a test of each model;
- **news**: llama.cpp builds, new GGUF models, AI news from RSS feeds, what's new in Corral;
- **from the terminal and as a service**: start, list, follow (`ps`, `top`, Prometheus metrics) and stop
  servers without the interface, and start them with the computer, restarted automatically if they crash;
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

## Control room and multi-model

The control room (v in the menu, in a dashboard or an editor, or a click on the server counter on top)
shows everything running on this computer and the servers linked from other hosts:

- on top the totals and a memory map: a bar for each GPU and the RAM, with a segment for each model that
  holds memory there. Each figure says where it comes from (measured by llama.cpp, from the driver, or
  estimated); what isn't known shows as «n/a», never as 0;
- then one tree: the single servers, and each multi-model profile's router with its models under it, each
  with its state, rules, requests and speed;
- at the bottom the selected one's details (file, quantization and preset, speeds over the last 5 minutes,
  requests and errors, memory, uptime, address, its own log lines), or its history (h: 24 h, 7 days,
  30 days) or the latest alerts (!).

| key | |
|---|---|
| enter | the server's dashboard |
| l · u | load · unload a router's model (asks when it's serving a request) |
| r | restart (a router's model: unload and load again) |
| s · S | stop (a second s kills) · stop all (asks, listing them) |
| a | start another model: checks the memory first |
| p · i · g | a router's model: pin · unload after N idle minutes · its GPUs |
| k · c · t · e | keep running on quit · copy the URL · try a prompt · edit its preset or profile |
| [ ] | the previous / next server (on a dashboard: that server's dashboard, nothing stops) |

**Rules.** A pinned model is loaded again when the router unloads it (to make room, or because it
ended), a few times at most before Corral gives up; one you unload yourself stays unloaded. A model with
an idle time is unloaded after that many minutes without requests (a pinned one never is). The GPUs
choose where a model goes (`--device`, and the split across several). Pin and idle time apply at once to
the running router, the GPUs at its next start. The profile editor shows and edits the same rules in its
model table. The router's dashboard, the control room and `corral load`/`unload` load and unload on
Corral's behalf, so an unload you asked for isn't taken for an eviction and a pin doesn't fight it.

**Starting another model** (a): Corral estimates what the model needs (what the router measured for it,
else llama-fit-params, else the file's size) against the memory free now. If it fits it starts; if it
fits after unloading other models it lists them (least recently used first, never a pinned one) and asks;
if it doesn't fit it offers a lighter preset of the model, starting it anyway, or cancelling.

**Alerts**: a crash, running out of memory, a model evicted to make room or failing to load, a queue that
keeps growing, restarts given up, a pinned model loaded again or an idle one unloaded. They show up as a
notification on any screen (the serious ones on the desktop too) and stay listed in the control room;
they're kept in `events.jsonl`, each model's numbers in `history/`.

Quitting Corral stops only the servers it started itself and didn't mark «keep running» (k); it asks
first, and shows which ones stay. Servers of another Corral, of `corral start --foreground` and of a service
keep running, and a server started elsewhere shows up here within a few seconds.

## Keys

A letter means the same on every screen that has that action: enter opens, esc or q goes back without
stopping or deleting anything, Ctrl+C quits (it asks first when servers would stop), ? or F1 lists the
keys of the screen, a starts, s stops, r restarts, x removes, n new, e export, c copy, d details,
/ filter, space pause.

Coming from 0.6: the memory estimate is on m (was v), a profile's INI on i (was v), the orphaned presets
on X (was o), pausing a log on space (was p); v is the control room everywhere; leaving a dashboard no
longer stops its server (s does). Starting a model that already runs asks whether to open its dashboard
or start another copy.

## API keys per client

On the «API keys (general, per client)» row of a preset or of a profile's router options, enter opens its
keys: a general one (yours, any value) and one per client, generated (n new, r rename, x revoke, c copy).
The configs exported for a client use its own key, else the general one; revoking one client's key leaves
the others working. The keys reach llama-server in a private file (`run/keys/` in the data folder,
`--api-key-file`), never on the command line; after a change Corral offers to restart the server, which
reads them at start. llama-server doesn't log which key a request used.

## More tools

- **Arena** (r in the menu): the same prompt to 2–4 running models (single servers, a router's models,
  other hosts' servers), the answers streamed side by side, each with time to the first token, tokens/s,
  tokens and why it ended; t sets system prompt, temperature, max tokens and «one at a time» (fair speeds
  on one GPU), c copies an answer, e saves the comparison as markdown in `export/arena/`.
- **Benchmark comparison**: tab switches the benchmark screen between the history, each setup across
  llama.cpp builds (the change from the build before, ▲/▼), and a model's quantizations and presets side
  by side.
- **Speculative decoding**: in the preset editor, enter on the draft model offers only the local models
  that can draft for this one (same tokenizer, much smaller, best first), enter on the speculative type
  the values this llama.cpp knows; b on those rows starts the model with and without the draft and shows
  the speedup.
- **llama.cpp updates** (installs): u installs the newer build of the active release next to it, checks
  that it starts and switches to it; z goes back to the install used before (the newer one stays).
- **Disk** (D in the models list): the space per source (Corral's folder, the extra folders, the llama.cpp
  and Hugging Face caches, LM Studio), the same file kept in several places (l joins them with a hard
  link on the same disk, x deletes one), the models not started for N days (g).
- **Models list**: * marks a favorite (listed first), t sets your own tags, / filters by name, folder,
  quantization and tags.
- Deleting or rebuilding something a running server uses is refused, with the offer to stop it first.
  Importing a shared preset shows first what goes beyond how the model runs (extra arguments, host, API
  key, RPC hosts, files) and doesn't select it.
- Hugging Face search, a repo's files and the news judge whether a model fits by the memory free now, next
  to the models already running.

## From the terminal

```sh
corral start qwen3-8b --preset long    # a model (a part of the name will do); waits until it's ready
corral start --profile coding          # a multi-model profile
corral status                          # the running servers and each router's models (--json for scripts)
corral ps                              # every model: memory and its source, context, slots, queue, tok/s
corral top                             # requests and tok/s, refreshed every 2 s (--once: one look)
corral models                          # the models with their presets, and the profiles
corral load coding qwen3-coder         # load (or unload) a model of a running multi-model profile
corral restart qwen3                   # stop and start again, with the preset it was started with
corral stop qwen3                      # by name, port or pid (a pid wins); --pid N, --all stops them all
corral service install --profile coding   # starts with the computer and again if it crashes
corral service list
corral service remove coding
```

Services use systemd (Linux), launchd (macOS) and the Task Scheduler (Windows: a task in the `Corral`
folder that starts when you log in, without a window, and starts the server again after a crash, 3 times
a minute apart; `corral service install` again moves a service of an older Corral there from the Startup
folder). On Linux, to start them even with nobody logged in, run `loginctl enable-linger`. `corral stop`
stops a service's server for good, until the next start; while a service runs, its profile's rules (pin,
idle time) apply. A server started from the terminal shows up in the control room of the next interface
you open, and the other way round.

`corral ps --json` gives the whole tree with its memory (each figure with its source, `null` when not
known); `corral status --prom` prints the Prometheus text format, one series per server or model with
the labels `server`, `model` and `host`, and only the values that are known: `corral_server_up`,
`corral_server_start_time_seconds`, `corral_model_state`, `corral_requests_processing`,
`corral_requests_deferred`, `corral_requests_total`, `corral_prompt_tokens_total`,
`corral_tokens_predicted_total`, `corral_tokens_predicted_seconds_total`, `corral_slots`,
`corral_slots_busy`, `corral_context_used_tokens`, `corral_context_size_tokens`,
`corral_generation_tokens_per_second`, `corral_prompt_tokens_per_second`, `corral_memory_bytes` (labels
`device`: gpuN, gpus, ram, and `source`), `corral_gpu_memory_used_bytes`, `corral_gpu_memory_total_bytes`,
`corral_ram_available_bytes`. The JSON of `status --json` and `models --json` is the same in both
languages: scripts and other computers' Corral read it.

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
`routers/` (the multi-model profiles' INI files), `export/` (the configs saved for clients, the arena's
comparisons), `run/` (the running servers, the API key files), `history/` and `events.jsonl` (each
model's numbers, the alerts), `cache/`. Several Corral windows, commands and services can save
`state.json` at the same time: each save merges with what the others saved.

## Development

The code is in three layers: `src/*.rs` is the logic (installs, models, presets, servers and their logs,
router, remote hosts, benchmark, optimize, the commands), with no terminal drawing in it; `src/tui/` holds
the screens, which call that logic and draw what it holds; `src/common/` is what both share (paths, saved
state, HTTP, processes, the palette).

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
cargo llvm-cov --ignore-filename-regex 'fake(_tool)?\.rs' --summary-only   # coverage (cargo install cargo-llvm-cov)
```

The tests touch neither the network nor your data: under `cargo test` the data folder and the home are
temporary folders, every web request goes to a fake local server (Hugging Face, GitHub, RSS feeds), and
llama.cpp and ssh are fakes too (`src/fake.rs`): screens, commands, servers, router, remote hosts and
tunnels really run, against those fakes, on Windows too, where `examples/fake_tool.rs` stands in for the
fakes' shell scripts (`cargo test` builds it; the fake hosts need Git for Windows' `sh`). Screens are tested by drawing them into
ratatui's `TestBackend` with simulated keys and clicks (`src/tui/tests.rs`);
`CORRAL_SHOW=1 cargo test tui:: -- --nocapture --test-threads 1` prints every screen drawn.
With a real llama.cpp and model:
`CORRAL_TEST_BIN=<bin folder> CORRAL_TEST_MODEL=<file.gguf> cargo test real_tune -- --ignored --nocapture`
tries «optimize» for real.

Every text is written in both languages where it's used: `tr!("Start", "Avvia")`, or
`trf!("{n} models", "{n} modelli")` for a text with values in it; tables use `[English, Italian]` pairs
read with `lang::pick` (see `src/lang.rs`). The tests are written against the Italian texts and run in
Italian; one test draws the menu in English.

CI runs the same checks on Linux, macOS and Windows, a build with Rust 1.88, the coverage (the fakes
left out), which mustn't drop below 85% of the lines, and `cargo audit` on the dependencies (known vulnerabilities). It
runs on main and on pull requests, not for a change to the README or the licenses alone.
A release is a commit that sets the version in `Cargo.toml` and on top of both changelogs, and a tag
`vX.Y.Z` on it: the Release workflow makes the GitHub release with that version's notes and attaches the
builds.
What's new in each version is in [CHANGELOG.md](CHANGELOG.md) ([in Italian](CHANGELOG.it.md)), which
Corral also shows in the news.

## License

At your option, [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). Unless you state otherwise, any
contribution submitted to this project is licensed under the same two licenses.
