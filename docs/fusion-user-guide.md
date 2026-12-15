# Fusion user guide

## Start
Run `autorouter` in a terminal inside a Git repository (tasks work on committed content and publish a verified local branch). It opens the full-screen Fusion interface: provider status, a prompt composer, a conversation with live task output, and a sidebar with providers, the task graph and the activity stream. Type an objective and press Enter. Provider discovery runs in the background and never blocks the prompt.

Fallbacks: `autorouter classic` (previous plain screen), `autorouter native` / `AUTOROUTER_START=native autorouter` (original native editor). Inside the interface, `/classic` and `/native` leave for those. Scripts and pipes keep the old non-interactive behaviour (the interface needs a TTY). If the Rust frontend is not installed, `autorouter` falls back to the plain screen.

## Keys
Enter send · Alt+Enter / Ctrl+J / trailing `\` new line · bracketed paste is inserted verbatim (never truncated, never auto-submitted) · Shift+Tab cycle mode · Ctrl+P command palette · Ctrl+K model · Ctrl+E reasoning effort · Ctrl+A provider panels side by side (1/2/3 focus one, 0 all) · Ctrl+T expanded task graph + activity · Ctrl+G diff · Ctrl+R sessions · Ctrl+N provider connections · Ctrl+X interrupt one worker · Ctrl+C interrupt all workers (twice to quit when idle) · Ctrl+O expand/collapse tool output · Ctrl+B toggle sidebar · PgUp/PgDn/wheel scroll · F1 help. `NO_COLOR` is honoured; state is always shown with a glyph and a word, never colour alone.

The objective limit is 6000 bytes (a backend safety limit). A longer prompt stays in the composer with an explanation; nothing is truncated or sent.

## Commands
`/help /model /effort /mode /provider /providers /agents /tasks /memory /diff /usage /resume /interrupt /files /verify /plan /collab /local /handoff /fixture /clear /native /classic /quit` — type `/` for completions. `/files a.py b.py` sets the paths workers may edit and `/verify "cmd"` the independent verification command (edits require one). `/plan` runs planning only. `/fixture FIXTURE [GRAPH]` selects the offline mock provider (tests and demos; no inference).

## Modes
`eco` cheapest sufficient route · `auto` task-dependent · `turbo` parallel independent work · `deep` stronger reasoning with selective independent review · `manual` explicit provider (`/provider`). The strategy and the reason it was chosen are printed at the top of each task.

## Providers
- **OpenAI Codex**: official Codex App Server and your ChatGPT sign-in (`codex login`). The panel shows the real usage windows reported by the client; an exhausted window shows *rate-limited*, the task is checkpointed, and the limit is never bypassed.
- **Anthropic Claude Code**: native session only (no automated subscription requests). Automated API use needs an API key plus `--allow-paid` and stays off by default.
- **Local Qwen**: optional llama.cpp worker, below.

## Claude Code native workflow
One-time: `autorouter claude install` (installs four skills into `~/.claude/skills` and registers the `fusion` stdio MCP server with `claude mcp add --scope user`; `autorouter claude status|uninstall`).
1. In the interface run a task (or `/plan`), then `/handoff NODE` — the subtask is shown as *awaiting user-authorized Claude session*; nothing runs.
2. In your own Claude Code session run `/fusion-task` (claims the task, reads the compact spec and committed files, you review the work, submits it). `/fusion-review` reviews evidence and verifier results, `/fusion-status` shows state, `/fusion-submit` submits work already done in the conversation.
3. Fusion applies the submission in an isolated worktree and runs independent Bubblewrap verification; the interface updates live (claimed → submitted → accepted/rejected).
The previous manual export/import (`autorouter handoff anthropic TASK --node N --out packet.json`, then `--result result.json --continue`) still works.

Run `autorouter handoff discover --all-workspaces` from a host terminal to list repository paths and counts of unclaimed Claude assignments in your AutoRouter state directory. `fusion_tasks` in a Claude Code session shows assignments for that session's repository. Start the session in the intended repository, or set `FUSION_PROJECT` in the MCP launch environment to select that repository explicitly.

## MCP server
`autorouter fusion-mcp` (stdio only, no listening socket). Tools: `fusion_objectives`, `fusion_memory`, `fusion_tasks`, `fusion_task_spec`, `fusion_claim`, `fusion_repo`, `fusion_files`, `fusion_publish_finding`, `fusion_submit`, `fusion_request_verification`, `fusion_test_results`, `fusion_request_handoff`, `fusion_report_blocker`. Subtasks are invisible until explicitly assigned; every mutation needs the per-node claim token; reads are committed content at the task revision; submissions pass the same ownership/evidence/size/credential checks as the manual import; verification runs in the existing verifier. It stores assignments in the existing task SQLite and reads the operator-approved Obsidian vault; it exposes no credentials. Codex users can optionally register it: `codex mcp add fusion -- ~/.local/bin/autorouter fusion-mcp` (Fusion-managed Codex workers still run with no MCP servers).

## Local Qwen
`/local start|stop|status` in the interface or `autorouter local status|start|stop|capabilities|bench|configure threads=6 context=8192 idle_seconds=600 gpu_layers=0`. It detects `llama-server` and `Qwen3.5-2B-Q8_0.gguf` in `~/.local/share/autorouter/local` (override with `AUTOROUTER_MODELS`, `LLAMA_SERVER`), refuses to start a second server on the same port, never downloads a model, binds to 127.0.0.1, starts on demand when a task could route to it (only if a local endpoint was configured or you pinned `local`), and an idle watchdog stops a worker AutoRouter started after `idle_seconds` without CPU activity. In-flight local requests are cancelled by closing the connection. The installed llama.cpp build has no GPU backend, so the Quadro M5000 is not used; see `docs/evidence/qwen-benchmark.json` for CPU thread sweeps.

## Resume, usage, diff
`Ctrl+R` or `/resume` lists sessions; unfinished ones resume (accepted work is reused, HEAD drift blocks integration). `/usage` shows reported tokens per provider and for the whole system; unknown stays unknown. `/diff` shows the verified branch diff.

## Benchmark, release, rollback, isolation
`python3 scripts/benchmark-suite.py validate|plan|run|report` (23 tasks, offline first; live runs need `--authorize-calls`). Install a release with `scripts/activate-fusion-release.sh` (builds the Rust frontend from the commit, switches the launchers atomically); `~/.local/lib/autorouter/releases/fusion-<rev>/rollback.sh` restores the previous launchers. Verification requires Linux Bubblewrap (`sudo apt install bubblewrap`) and is never silently disabled.

## Visual validation
`scripts/tui-scenarios.py OUT_DIR 80x24 100x30 120x40 160x50` drives the real interface in a PTY (needs `pyte`) and saves screen captures; results from the V5 session are in `docs/evidence/tui/`.

## V5.1: large objectives, local acceleration, routing, streaming

**Why 6000 bytes existed.** `fusion.new_state` rejected objectives over 6000 bytes, and the Rust composer repeated the check. The objective is copied into every provider prompt and counted against the context budget, so it was a blunt guard, not a model limit. It is now `--max-objective` (default 262144, hard cap 1048576), checked together with `--context-bytes` (raised to 1,000,000) and a token estimate against `--max-tokens`. Oversize input is **rejected with the exact flag to raise; it is never truncated**. The TUI reads the limits from the backend (`hello.limits`) and keeps the draft in the composer on any rejection.

- `--spec PATH` (alias `--objective-file`, repeatable) attaches a UTF-8 specification whole, with a sha256/bytes receipt recorded in the task state. Binary or credential-like files are refused. In the TUI: `/spec PATH ...`; `/limits objective=N context=N tokens=N` shows or sets limits for the session.
- Multiline input: Alt+Enter / Ctrl+J, bracketed paste (an 80 KB paste stays responsive in the PTY test).
- Specs travel once as the parent objective; node objectives are short (see Routing).

**Local Qwen acceleration.** The CPU llama.cpp build is untouched. A separate Vulkan build (`~/.local/share/autorouter/llama-vulkan-b12780`) drives the Quadro M5000. Backend `auto` (setting `backend`: auto|cpu|vulkan) uses it when it lists a device and falls back to CPU if it fails to start. Measured on Qwen3.5-2B Q8_0, `docs/evidence/qwen-v51-backends.json`:

| config | prompt tok/s | generation tok/s | end-to-end (934 prompt + 64 gen) | memory |
|---|---|---|---|---|
| CPU 6 threads (V5 baseline) | 62.5 | 14.5 | 4.62 s | 2.2 GB RAM |
| CPU 8 threads | 74.6 | 14.9 | not run | 2.2 GB RAM |
| Vulkan, 12 layers | 281 | 23.3 | not run | 1.7 GB VRAM |
| Vulkan, 20 layers | 300 | 33.1 | not run | 2.2 GB VRAM |
| **Vulkan, all layers (selected)** | **316** | **49.9** | **1.44 s** | **2.5 GB VRAM** |

Generation stays flat with depth (49.4 tok/s at 2048 tokens of context); load takes about 2 s. CUDA was not attempted: the driver is CUDA 13 and no toolkit is installed, and CUDA 13 dropped Maxwell. 12 CPU threads still oversubscribe (V5 measurement).

**Qwen roles** (`scripts/eval-qwen-roles.py`, `docs/evidence/qwen-v51-roles.json`; small hand-labelled sets, so treat margins as indicative):

| role | deterministic | Qwen | decision |
|---|---|---|---|
| task classification (20) | 12 | 17 | enabled, additive label only |
| file relevance (12) | 7 | 11 | enabled as a re-ranker over deterministic candidates |
| log extraction (12) | 11 | 12 | disabled: one case is not an advantage and regex is exact and free |
| next action after failure (7) | 7 (the table is the spec) | 3 | disabled |
| small verified edit (22-task suite) | n/a | 7/22 verified | not routed automatically |

Assistance only uses an already-running server, never starts one, never downloads, and falls back silently to the deterministic result. Disable with `--no-local-assist`.

**Routing.** Parallel work is chosen only when the committed import graph shows independent file groups, a second provider exists, and the task is large enough to repay coordination. The planning LLM call is replaced by deterministic decomposition (`repo_index.py`, `fusion_plan.py`); the index is cached per commit. Reasoning effort follows difficulty, risk, objective size and prior failures. A node that owns files but proposes no edit now stops as `insufficient_progress` before verification or repair.

**Streaming.** The Codex App Server notifications `item/agentMessage/delta`, `item/reasoning/summaryTextDelta`, `item/commandExecution/outputDelta` and `item/fileChange/patchUpdated` are forwarded; raw reasoning (`item/reasoning/textDelta`) is never read. Fusion turns are schema-constrained, so the live assistant text is the growing `summary` field extracted from the partial JSON. Display summaries need `AUTOROUTER_REASONING_SUMMARY=auto|concise|detailed` (off by default). They render in the conversation as separate "provider stream" and "Reasoning summary" entries, apart from structured task events. **Live Codex streaming is unverified** (the 5-hour allowance was exhausted); it is covered by recorded-shape unit tests and an offline mock replay (`AUTOROUTER_MOCK_STREAM=1`, test-only).

**Native Claude handoff.** `python3 scripts/prepare-native-handoff.py [DIR]` creates a tiny repo and assigns one node to your native session without calling any model. See the printed steps.

**Efficiency benchmark status (V5.1).** Measured offline (`docs/evidence/offline-efficiency.json`): across the 23 tasks the V5.1 rule needs 23 provider calls in every mode where V5 needed 25 in auto/turbo (it parallelised the one import-coupled two-file task and paid a planning call). That is policy-level counting, not tokens, on a suite with a single multi-file task. A Qwen-only arm verified 7 of 22 single-file tasks (debugging 3/5, documentation 2/2, terminal 2/2, feature 0/6, refactoring 0/4, comprehension 0/3) for about 9.9k local tokens and zero subscription tokens. **Live arms A–F are not run**: direct Codex, Fusion Eco, Fusion Auto, Fusion with Qwen and Fusion with a selective native Claude review (`scripts/benchmark-suite.py plan` prints the 138-cell matrix; `run --authorize-calls N` is the only way live calls start, and the Codex allowance is currently exhausted). The 43.2% figure from the earlier fixture benchmark is not shown to generalise.
