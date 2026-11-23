# What's new in Corral

**English** · [Italiano](CHANGELOG.it.md)

Shown in the news (source «Corral»): each version is a `## version — date — in short` heading followed by its
`- …` lines. The two versions of this file list the same versions, with the same dates.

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
