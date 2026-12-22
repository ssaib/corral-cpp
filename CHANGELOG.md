# What's new in Corral

**English** · [Italiano](CHANGELOG.it.md)

Shown in the news (source «Corral»): each version is a `## version — date — in short` heading followed by its
`- …` lines. The two versions of this file list the same versions, with the same dates.

## 0.7.0 — 2026-12-18 — control room, multi-model rules, ps/top, per-client keys
- Control room (v from the menu, the dashboards and the editors, or a click on the server counter on top) in place of «running servers»: the totals, a memory map of each GPU and the RAM with a segment per model that holds memory there (measured by llama.cpp, from the driver or estimated: «n/a» when not known, «—» with no GPU, never 0), every server in one tree with each multi-model profile's models under it, and the selected one's details: file, quantization and preset, speeds, requests, memory, its own log lines; h its history (24 h, 7 days, 30 days), ! the latest alerts. A server you stopped shows as stopped, not as ended.
- From the control room: load and unload a router's models (l, u, one request to the router at a time), restart (r), stop (s, S for all), copy the URL, try a prompt, edit the preset or the profile. a starts another model after a memory check: it starts if it fits, otherwise it offers to unload the least recently used models first (never a pinned one) or to use a lighter preset; where the GPU's free memory can't be read (AMD or Intel through Vulkan, say) it starts the model and lets llama.cpp's --fit decide.
- Rules for a multi-model profile's models, in the control room (p, i, g) and in the profile editor: pin (loaded again if the router unloads it), unload after N idle minutes, which GPUs. Pin and idle time apply at once to a running router, a service's too; the GPUs at its next start. A model you unload (here, from another Corral or with `corral unload`) stays unloaded until it's loaded again; pinning an unloaded model loads it. With several Corrals open, only one of them applies a router's rules and records its alerts and history.
- Alerts: a crash (of a server this Corral took over too), running out of memory, a model evicted or failing to load, a growing queue, restarts given up show up as notifications on every screen (on the desktop too for the serious ones) and stay listed in the control room; each model's numbers are kept for its history, counted once even when another Corral takes the server over.
- [ and ] on a server's dashboard open the previous or next running server's dashboard in its place, nothing stops. Dashboards open compact (a summary over the log, d for the details) with the server's name in the title.
- Router dashboard: loads and unloads are Corral's own (an unload asked there isn't taken for an eviction, and a pinned model isn't reloaded against it); digits and clicks only select a model, and enter asks before unloading one that's serving requests.
- Per-client API keys: a preset or a multi-model profile can give each client (Open WebUI, Continue, aider, a phone…) a generated key of its own, to revoke without touching the others (enter on the API key row: n new, r rename, x revoke, c copy); the client exports use it, OpenCode's and those of a router on another computer included (with Corral up to date there). Keys reach llama-server in a file only you can read, never on the command line, and are never shown whole: a copy shows only their start, an export of a router that stopped masks them.
- Leaving a dashboard (esc, q) no longer stops its server: s stops it. Ctrl+C quits from every screen; with servers running it asks (stop them, keep them running, cancel), stops them all at once, and only those this Corral started itself: another Corral's, `corral start --foreground`'s and a service's keep running; a server left behind by a Corral that was killed is taken over. A server started elsewhere shows up within a few seconds.
- Starting a model that already runs asks: its dashboard, another copy, or cancel. Changing the preset or profile a server runs offers to restart that server (r, naming it); a restart uses the preset the server was started with and keeps the port it had.
- Keys: memory estimate on m (was v), the profile's INI on i (was v), orphaned presets on X (was o), pause on space (was p); v is the control room everywhere; ? or F1 shows the keys of every screen.
- New `corral ps [--json]`: every running model as a tree, each router's models under it, with the memory each holds on the GPUs and in RAM and where the figure comes from, the context used, slots, queue and tokens/s; then the GPUs and the RAM free.
- New `corral top [--once]`: requests (ACTIVE+QUEUED) and tokens/s of every server and model, every 2 s, in plain text (over SSH and in scripts too).
- New `corral load <profile> <model>` / `corral unload …` for the models of a running multi-model profile (the model by its id or its file's name), and `corral restart <name|port|pid>`, which starts the server again with the preset it was started with (for a service's server it refuses, naming the command that restarts the service).
- `corral status` lists each router's models; `status --json` adds `models` and `owner`; new `corral status --prom`: the servers' and models' metrics in the Prometheus text format, with the labels server, pid, model and host, only the values that are known.
- `corral start` of a model or profile that's already running says where it runs instead of starting a second copy on another port: `--another` starts one anyway, and `--foreground` (a service started again) stays with the running server. It also marks the model as used, as the interface does.
- `corral stop`, `restart`, `load` and `unload` also find a server by its model's file name or a part of it (e.g. `Q8_0`); a pid wins over another server's port, `--pid N` for scripts, and stop says when a server is still running. A service's server stays stopped, and a profile's rules apply while a service runs.
- Windows: `corral service install` registers a Task Scheduler task that starts corral.exe itself at logon, with no script and no hidden console (a console window may flash at logon); after a crash Corral tries again 3 times, a minute apart, and a stop asked for isn't retried; its output goes to logs/service-NAME.log. Installing again replaces an older service of the same name (0.6's Startup scripts too), and `service list` and `remove` handle the older kinds. Windows Defender may flag an unsigned corral.exe that registers itself to start at logon: if it does, use a signed release or build your own, or don't use the service.
- New option `--home DIR` (before the command): the data folder, instead of $CORRAL_HOME.
- Windows: `corral start` returns once the server is ready even when its output goes to a pipe (`| tee`, `$(…)`, ssh); it used to wait until the server ended.
- Windows: characters typed with AltGr (`[ ] @ # { }` on Italian, German or French keyboards) work in every text box and filter, and as keys.
- Linux and macOS: a server started by a Corral that ignores Ctrl+C (run in the background from a script, `corral … &`) stops at the first stop again, instead of waiting for a second one.
- New arena (menu › r): the same prompt to 2–4 running models (single servers, a router's models, hosts' servers), the answers streamed side by side with time to the first token, tokens/s, tokens and why it ended, or that it was cut short (a crash, a lost connection); system prompt, temperature, max tokens and «one at a time» for fair speeds on one GPU (t); copy an answer, save the comparison as markdown.
- Benchmark: two new views (tab): each setup across llama.cpp builds with the change from the build before (▲/▼), and a model's quantizations and presets side by side; the screen also says whether the last update made this preset faster or slower. Results remember the preset and the build.
- Speculative decoding in the preset editor: the draft model chooser offers only the local models that can draft for this one (same tokenizer, much smaller, best first), the speculative type chooser the values this build knows, each explained; b on those rows measures the model with and without the draft and shows the speedup (a run cut short doesn't count).
- Client configs: new exports for Open WebUI, Continue, Cline/Roo Code and aider; the context advertised per model is a slot's when the slots don't share their KV cache; the environment scripts quote API keys safely.
- llama.cpp updates: u in the installs downloads the newer build of the active release next to it, checks that it starts and switches to it (esc stops it, that's not a failure); z goes back to the install used before. Reinstalling a release no longer deletes the old one first: the new one is swapped in only when complete.
- Disk (D in the models list): the space per source (Corral's folder, the extra folders, the llama.cpp and Hugging Face caches, LM Studio), the same file kept in several places (joined with a hard link on the same disk, or deleted; the copy that stays and other apps' files never are), the models not started for N days (a draft, LoRA or profile model counts as used with its owner, and isn't offered while a preset names it). A delete says which presets, favorite and tags Corral forgets.
- Models list: favorites first (*), your own tags (t) and a filter (/) over name, folder, quantization and tags.
- Deleting a model or an install, or rebuilding one, while a running server uses it is refused, with the offer to stop those servers first.
- Importing a shared preset no longer selects it and shows first what goes beyond how the model runs (extra arguments, host, API key, RPC hosts, files, /props, /slots and /metrics turned on); paths that don't exist here are left out.
- What fits now: Hugging Face search, a repo's files and the news judge a model by the memory free now, next to the models already running (only those that hold GPU memory count, and a preset tied to one GPU is sized on it), and the recommended quantization follows it while the screen is open.
- The memory estimate and «optimize» keep room for the mmproj (vision) and the draft model; benchmarks with the GPU layers on auto no longer run out of memory.
- Hugging Face: TQ1_0/TQ2_0, FP8, NVFP4 and MXFP4 quantizations, an unknown quantization split in parts is one choice, file names with #, % or spaces, a folder downloaded from another branch keeps it. A model that can't be replaced because a server has it open keeps the downloaded data: the next try finishes without downloading again.
- Several Corral windows, commands and services can save at the same time: each save merges with what the others saved, and state.json can't be left truncated.
- Sturdier servers: reached on 0.0.0.0 and IPv6 addresses; address, port and API key read from the final command line (`--port` in the extra arguments, `--api-key-file`); two servers started together never get the same port or log; a server stopped on purpose isn't restarted as if it had crashed; a forced stop of a router also ends its models' processes; a model file whose name has a comma, or given as `--model=…`, is seen as in use.
- Windows: a server's pid is checked against its start time before it's taken for running or killed; removing an install right after its server stopped, or a file an antivirus is scanning, waits a moment instead of failing; ports the system reserves are skipped.
- Lighter: one GPU sampler for every server; a router's models' metrics read every 5 s (less often with `--sleep-idle-seconds`), so idle models aren't kept awake; GPU memory the driver can't tell (Windows WDDM) shows as n/a, not 0; a long log replays its start and its last 256 KiB; model folders, servers left running and the recipes' models are read in the background.
- «Reset to defaults» in the preset editor keeps the API key, the host and the mmproj, and says so.
- A delete of the active llama.cpp install that fails leaves it the active one; an imported release folder shows its backend (cpu, cuda, vulkan…) instead of «?».
- Smaller fixes: builds with jinja off by default get --jinja when the preset wants it; a malformed GGUF can't crash Corral; importing two llama.cpp folders with the same name keeps both; a multi-model profile warns when a model's preset uses other computers' GPUs; «now» instead of «1 min ago» for what is less than a minute old.
- `corral --help` lists the new commands and options, client formats, the arena, the disk screen and the installs' update and rollback.
- Tests: the whole suite, fake llama.cpp and ssh included, runs on Windows too.

## 0.6.0 — 2026-11-23 — card menu, optimize, parameter help
- English and Italian: the interface, the commands, the help and these notes speak English, or Italian with CORRAL_LANG=it or an Italian system locale.
- Main menu redesigned: the hardware on top, then the actions as cards grouped by what they're about (models, servers, system), each with its state (local models, running servers, news to read, installs…); arrows, Tab, the card's letter or a click.
- Optimize (from the menu or the preset editor): three presets of the model made for this computer. lite leaves a quarter of the VRAM free, normal keeps up to 32k of context all on the GPU if it fits, max the longest context that fits. Each one is sized by llama-fit-params and measured with llama-bench (pp512 and tg128), then saved as the «lite», «normal» and «max» presets.
- Parameter help: under the preset table a box always explains the selected parameter, with its flag and default; ? opens the full explanation with a practical tip. For the multi-model profiles' options too.
- New preset parameters: «VRAM to leave free» (--fit-target) and «auto-fit's minimum context» (--fit-ctx).
- The benchmark also passes the preset's batch, ubatch, split across GPUs, MoE experts in RAM and tensor overrides to llama-bench.
- A polished interface: a bar on top with where you are, the install and the running servers, the keys at the bottom; panels with neutral borders that take a colour only when it says something (focus, running, error), lowercase titles, dialogs over a dimmed screen, notices with a coloured stripe. The server dashboard uses the same frame, with its state on one line.
- Keys always in view: when a screen's shortcuts don't fit on one row the footer takes two, and Esc is never the one left out (the dashboards used to lose it).
- Colours: NO_COLOR turns them off (bold, dim and reverse video still mark what matters), terminals without 24-bit colour (Apple Terminal, the Linux console, rxvt, GNU screen) get the nearest of the 256, and COLORTERM=truecolor forces 24-bit.
- Safer: control characters in text from outside (feeds, a GGUF's metadata in a server's log, a model's answer, another host's data) no longer reach the terminal, where an escape sequence could write the clipboard or clear the screen; downloaded file names can't carry them; a server's log line can't pass for one of Corral's own messages to another computer; the logs folder is readable by its owner only, and an API key left on the command line isn't written in the log.
- `corral status` and `corral stop` no longer take another program for a server: after a reboot a server's old pid may belong to something else, which `stop --all` used to kill.
- `corral service install` on Windows too: a script in the Startup folder starts the server when you log in, in a minimised window.
- On a Mac the dashboard shows the GPU too (Apple Silicon): its memory in use and how busy it is.
- ratatui 0.30: the dependencies have no known advisories left (`cargo audit`).
- `corral --version`; each release on GitHub comes with a build for Linux (x86_64 and ARM64, static), macOS and Windows.
- When a server doesn't start, the reason shown is the real cause and not the «exiting due to…» that follows it; with an architecture the installed llama.cpp doesn't know, it suggests updating it.
- Tests: every screen, the commands, the servers, the router and the remote hosts are tried against a fake llama.cpp, a fake ssh and a fake web, with no network and without touching your data; CI measures the coverage (over 85% of the lines).

## 0.5.0 — 2026-11-14 — one model across several computers (RPC)
- A model can also use other computers' GPUs: in the preset, «other hosts' GPUs (RPC)» picks hosts from ~/.ssh/config, and at launch llama-server gets `--rpc` with the tunnels to their RPC servers.
- On each host Corral starts llama.cpp's RPC server on 127.0.0.1 only, reachable through the ssh tunnel, with its weight cache, and stops it when the link ends; if the host also has an integrated GPU it lends only the dedicated ones.
- The lent GPUs show up in the dashboard with the host's name; a different llama.cpp version on the host is flagged.
- Source builds include RPC (`-DGGML_RPC=ON`) and the RPC server.
- `corral start` with a preset that uses other hosts needs `--foreground` (it works as a service too).

## 0.4.0 — 2026-11-14 — remote hosts over SSH
- Remote hosts: the hosts in ~/.ssh/config, reached with your ssh (keys, agent, ProxyJump); for each one its GPUs, running servers, models and profiles.
- A server on another computer links in here through a tunnel: dashboard, prompt test and configs for OpenCode and Qwen Code as for a local server, with the host's log and GPUs.
- From here you start and stop a server on the host; «o» opens the host's Corral in this terminal, «u» copies this Corral there if the host has the same system and processor.
- Commands: `corral models` lists the models with their presets, and the profiles. `corral status --json` is now an object: the version, the system, the GPUs and the servers in `servers` (before it was just the list of servers).

## 0.3.0 — 2026-11-14 — commands, services, SSH, automatic restart
- Commands without the interface: `corral start`, `corral status` (in JSON too) and `corral stop` start, list and stop models and profiles, from scripts too.
- Services: `corral service install` starts a model or a profile with the computer and restarts it if it crashes (systemd on Linux, launchd on macOS).
- Over SSH: «o» copies the address and shows the tunnel to open on your computer; if the connection drops the servers keep running and the next Corral picks them up.
- Automatic restart: a server that crashes after starting comes back by itself, at most 3 times in 5 minutes.
- API key: no longer visible in the process list or in the logs; state.json, the server files and the exported configs are readable by you only, an exported preset doesn't contain it, and Corral warns if a server is reachable on the network without a key.
- GPUs in the dashboard: besides memory, load, temperature and power (NVIDIA and AMD).
- Desktop notifications, or the terminal's own over SSH too, when downloads, builds and benchmarks finish and when a server crashes.

## 0.2.0 — 2026-11-13 — multi-model, agents and flows, news
- Multi-model: profiles with several models behind one endpoint (llama-server in router mode), each with its Corral preset; loaded at startup or at the first request, with a limit of models together and a memory margin.
- Router dashboard: each model's state, load/unload with a click, tokens/s per model, a prompt test, the child models' logs.
- Agents and flows: recipes for a coding agent, multi-agent (orchestrator + worker), RAG (chat + embedding + reranker), vision and an agent in the Web UI with the built-in tools and MCP servers.
- Config export for OpenCode, Qwen Code, Python (OpenAI SDK, LangChain, CrewAI) and environment variables, with a test of each model (tool calling, embedding, rerank).
- Presets: a new «model use» parameter (chat, embedding, reranker) and pooling for embeddings.
- News: llama.cpp builds and releases (with direct install), new GGUF models from the best-known quantizers filtered for your hardware, AI news from editable RSS feeds, what's new in Corral.
- The old Python version is gone: run.sh now builds and starts Corral.
- Safer: a build named «..» can no longer delete the data folder; state.json is saved with no risk of being left half-written, and an unreadable one is set aside instead of being overwritten.
- No more crashes in narrow terminals; news links open only if they're web pages; renaming a preset updates the multi-model profiles that use it, and deleting it is blocked while a profile uses it.

## 0.1.0 — 2026-11-13 — Corral in Rust
- llama-manager rewritten in Rust for Linux, macOS and Windows, with a full-screen interface usable by keyboard and mouse, and a startup screen.
- llama.cpp installs: prebuilt releases per system and GPU, source builds, imported folders, update to the latest build.
- Models: search and download from Hugging Face with resume, suggestions for your hardware, extra folders and other sources (HF cache, LM Studio).
- Named presets per model, memory estimate with llama-fit-params, benchmark with llama-bench.
- Live dashboard: startup, slots, throughput, metrics, a filterable log, a test prompt; background servers picked up again after a restart and stopped the graceful way on quit.
