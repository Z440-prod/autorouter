# AutoRouter Velocity 6.2.1

## Using it

| Command | What it does |
| --- | --- |
| `autorouter` | the native Codex terminal on the pinned engine, with AUTO routing |
| `autorouter resume` | pick up a saved session |
| `autorouter fusion` | the Fusion terminal |
| `autorouter run "task" --verify "command"` | one verified task without a terminal |
| `autorouter status`, `providers`, `doctor` | health |

A plain `codex` on `PATH` is your own installation, not the pinned engine.

## Production recovery

- The pinned Codex 0.177.4 executable and its sidecars were present. The executable is static PIE
  and runs on the host without an ELF interpreter or shared libraries. An exact reproduction used a
  symlink as the configured engine path. With only the alias readable, Bubblewrap could not re-exec
  the physical binary and returned `execvp … No such file or directory`. Granting read access to
  the physical executable restored commands. Velocity now resolves the engine path before launching
  Codex and constructing its profile. Omitting the read grant altogether produces the same message, and on the default install the
  configured engine path is not a symlink. The reported incident's cause is therefore plausible but
  not confirmed, and it may recur; the incident's original launch arguments were unavailable.
  The installed 8f7f966 launchers ran a fresh sandboxed command through both `exec` and the terminal.
- The running systemd App Server predated the last launcher activation. Its PATH lacked
  `~/.local/bin`, where the locally installed Node 24.22.3 was linked. Codex loads the trusted
  `UserPromptSubmit` hook from Ponytail 5.3.3's `hooks/claude-codex-hooks.json`. Its `node -e`
  command loads `hooks/ponytail-mode-tracker.js`; `/bin/bash` emitted `node: command not found`
  and exited 127 with the service's PATH. The same command succeeded once the Node directory was
  available. The runtime now adds the user bin directory as a fallback without altering hook trust.
  Activation restarts an existing App Server so it picks up the new launcher environment.
- Fusion MCP task discovery now stays within the repository bound at session startup.
  `autorouter handoff discover --all-workspaces` provides explicit host-side discovery. Project
  MCP and managed retrieval keep foreign records out of shared-vault results even when Project
  Context is off. The shared `memory-mcp` server (Rust and Python) applies the same project filter, from the
  checkout it was started in and before its result limit. Legacy records without provenance retain
  their shared scope. `memory_status` still reports the whole-vault note count, and operator-side
  searches (terminal and admin) are not scoped. Note headers are parsed from the note text on every
  read. Hand-written headers with a quoted key, a tab before a `#` comment or a revision shorter
  than 7 characters are not recognised as belonging to another project. Past 5,000 matching foreign
  notes, a local note can be missed. The native workspace
  store is under `AUTOROUTER_HOME` (or `$HOME/.local/state/autorouter`); a separate `XDG_STATE_HOME`
  alone only isolates Velocity preferences and routing state.
- `autorouter doctor` initializes the App Server and runs an actual workspace sandbox command. It
  checks the engine bind, working directory and `/tmp` denial. The install preflight checks the
  pinned executable and its required sidecars. The sandbox profile still denies unrelated paths,
  `/tmp` and network access.

Repeatable gates on Linux, using the locally staged pinned Codex binary and candidate launcher:

```sh
scripts/validate.sh
cargo test --locked --manifest-path runtime/Cargo.toml --workspace
cargo clippy --locked --manifest-path runtime/Cargo.toml --workspace --all-targets -- -D warnings
python3 scripts/benchmark-suite.py validate
python3 scripts/test-velocity-routing.py /path/to/codex /path/to/autorouter
python3 scripts/test-velocity-routing.py --terminal-only /path/to/codex /path/to/autorouter
python3 scripts/test-velocity-runtime.py /path/to/codex /path/to/autorouter --runs 1
python3 scripts/test-velocity-jobs.py /path/to/codex /path/to/autorouter
python3 scripts/test-velocity-providers.py /path/to/autorouter
```

The routing test runs the real terminal and Bubblewrap against a loopback provider, including a
trusted prompt hook under a restricted PATH, multiple model/effort selections, verified memory,
file operations, compilation, cancellation, exit, resume and a prompt after resume. Compaction is
checked only over scripted RPC in the full gate, not in the terminal. The separate signed-in
check runs two short prompts against an existing App Server, then resumes without a third prompt.
Any unexpected hook failure fails either PTY gate.

```sh
python3 scripts/test-native-pty.py "$HOME/.local/bin/autorouter" \
  --production --log /path/to/private/velocity.pty
```

The Rust fixture validators use unique build and compiler temporary directories inside their task
workspaces. `validate` requires each Rust original to compile and fail verification and each reference
to pass. The iterator check rejects `while`/`loop`, indexing and `for` loops that do not iterate a
filtering adapter, requires an adapter call, and uses separate behavioral assertions. A recursive walk
with an unused adapter still passes. Revalidate after a Rust compiler update because textual MIR can change.

## Historical build `8f7f966` (2026-12-14)

Interactive and Claude Code sessions gained project memory in this build. The production recovery
replaced its rollback chain because the old chain includes the handoff disclosure. See [context.md](context.md).

## Build `272d6b3` (2026-12-14)

Project memory is judged by its dependencies; see [context.md](context.md).

## Build `c2a6574` (2026-12-14)

This build fixed the background service permissions described below. The newer recovery also fixes
handoff discovery and is the rollback floor for production.

## Fixed: sessions opened through the background service (2026-12-14)

With `autorouter-velocity.service` running, a new interactive session ran in AutoRouter's state
folder instead of the folder you started it in, and could **read the whole filesystem** and write
under `/tmp`, because the terminal sends no folder and the generic `workspace-write` sandbox over
`--remote`. `8a4e797` and every later build before this fix did this; `run`, `exec`, jobs and Fusion
did not. The relay now supplies your folder and leaves the sandbox to the AutoRouter profile, and
pinned-model sessions go through it too. Sessions saved while the bug was present keep the state
folder when resumed, with the restricted permissions.

## Context-first framework (2026-12-14)

An always-on policy is now installed in AutoRouter, Codex and Claude Code: see
[context.md](context.md).

## Build `00d085f` (2026-12-14)

The production runtime is Rust: sessions, Fusion, administration and all four timers. The
[migration inventory](native-migration.md) lists the Python that remains and why. The update timer now
only reports a newer upstream release; it builds nothing. Manual `update stage` removes its Cargo
output and keeps the two newest candidates it made itself.

Saved sessions resume again. Until this build `autorouter resume` failed with "Permission overrides
are not supported when resuming a remote task" (also in `8a4e797`).

Gates on this commit: 274 Python tests with none skipped and 16 ledger tests; runtime and core Rust
tests; strict Clippy and formatting; `cargo audit` on three lockfiles with no advisories; the oracle
(10/10); the routing (with the real terminal and a saved-session resume), job, provider and runtime
scripts; the Forge consumer. Install and rollback were rehearsed in a temporary HOME at `164ebae`;
the activation script is unchanged since. A real Claude Code session on the Pro subscription claimed,
submitted, handed off and verified a task through `fusion-mcp`, and one live OpenAI task verified.

Roll back with `~/.local/lib/autorouter/releases/fusion-00d085f/rollback.sh`, which restores
`164ebae`; running that release's `rollback.sh` then restores `8a4e797`.

Known limitations:

- `/resume` typed inside a running terminal is still refused; start with `autorouter resume`.
- The resume picker can list Fusion's internal worker threads. Their temporary folders are gone, so
  they cannot be reopened; neither can any session whose folder was under `/tmp` or was deleted.
- `autorouter-memory.service` keeps an old base unit; a drop-in points it at the current launcher.
- Claude claims have no expiry. Recover with `autorouter handoff anthropic TASK --node NODE --reassign`.
- Cancelling applies to running turns; an assignment waiting for your session has nothing to cancel.
- Running the test suites concurrently on this machine can exceed their timeouts.
- The local model server is not running, so `local` reports unavailable.
- `run --help` still comes from Python.
- No benchmark shows that routing improves correctness or saves tokens.

## Installed build `d241e0c` (2026-12-13)

- **Escalation** now needs a test, build or lint that keeps failing after two further rounds of file
  changes. Reproducing a failure, one failed repair and exploration commands do not count.
- **Sub-agents:** `autorouter delegation [off|auto|on]`. Auto, the default, passes no setting, so the
  engine delegates only on request and your Codex configuration applies.
- **Provider adapters are Rust** for `run`, `connect`, `status`, `doctor` and Fusion.
  `AUTOROUTER_NATIVE_PROVIDERS=0` selects the Python ones. Orchestration is still Python.
- Rollback to the previous build: `~/.local/lib/autorouter/releases/fusion-d241e0c/rollback.sh`.

## Changed since RC3

- **Graph service works.** Graph roots come from `graphs.<name>` in `config.json`, else the root each graph already records, else (for `autorouter`) the installed sources. A missing project is skipped. Nothing depends on a directory beside the release. Existing graph data, including earlier `.corrupt-*` copies, was left in place.
- **Unchanged graphs are not rebuilt.** A file-time walk replaces a `graphify` run: on the 5,066-file native graph, 7.7 s wall, 7.7 CPU-seconds and 544 MB peak became 0.03 s and 4.7 MB. An edit that preserves an older modification time is missed until `graph refresh --force`.
- **Native memory watcher.** The existing `autorouter-memory.service` now runs the Rust binary (8.4 MB RSS).
- **Background jobs** (below).
- **`autorouter-core` crate** holds state, memory, watcher, graph and MCP.

## Live check and intelligence pilot (2026-12-13)

The live check ran the relay against the signed-in provider: a turn started on Sol medium and switched to Astra high after two failed commands. `astra/low` with Fast and `astra` with Persistent effort were both accepted, which shows the settings are valid, not that they change speed or quality.

Four tasks with hidden verifiers, one run each, on the RC4 engine configuration (`benchmarks/perf/velocity-intelligence.json`, totals):

| Arm | Passed | Wall | Provider requests | Uncached input | Cached input | Output | 5-hour window |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Direct Astra high | 4/4 | 167 s | 24 | 30k | 335k | 4.5k | 4 points |
| AUTO per task | 4/4 | 169 s | 25 | 47k | 363k | 5.0k | 1 point |
| AUTO via terminal relay | 4/4 | 173 s | 25 | 65k | 343k | 5.4k | 2 points |

AUTO chose Sol medium for three tasks and Astra high for the concurrency bug, with no quality difference on these tasks and less of the allowance window used. The window figure is coarse (whole percentage points) and the sample is far too small to rank the arms. **No switch happened inside any relay turn, so this says nothing about whether mid-turn switching helps.** That needs tasks that fail on the first model. No Code Mode ablation: the models are Code Mode only, so there is no real control. No Fusion arm: Fusion is not native yet.

The first relay-arm run was invalid: a fixture bug denied the sandbox the engine binary, so every command failed. The arm was rerun; the invalid rows are in commit `d953ee2`. For a larger evaluation use `--repeats N --stop-at PERCENT`.

The extra uncached input in the AUTO arms is provider cache misses on Sol, not harness additions: see [context-overhead.md](context-overhead.md).

## Harder suite and an escalation bug (2026-12-13)

Six ordinary bug reports with hidden verifiers (`--suite hard`, `benchmarks/perf/velocity-hard.json`). One task was invalid: its verifier demanded behavior the prompt never asked for, and all three arms fixed the reported leak. On the five valid tasks:

| Arm | Passed | Wall | Provider requests | Uncached input | Output | 5-hour window |
| --- | --- | --- | --- | --- | --- | --- |
| Direct Astra high | 5/5 | 338 s | 41 | 43k | 10.6k | 5 points |
| AUTO per task (Sol medium) | 5/5 | 281 s | 35 | 50k | 10.1k | 5 points |
| AUTO via relay | 5/5 | 336 s | 36 | 111k | 11.8k | 5 points |

The tasks did not separate the models: Sol alone passed all five, so no escalation could have helped. The relay arm still switched to Astra, twice among the valid tasks and once on the invalid one. Each switch was triggered by exploration commands exiting non-zero (a missing `AGENTS.md`, `git log` in an empty repository), and it roughly doubled uncached input through the cold cache and resent instructions. **Fixed after this run:** only failing tests, builds and linters now count. A check run another way (a custom script, a heredoc) is missed, which keeps the current model.

The allowance advantage seen in the pilot did not reproduce here: all arms used the same number of window points.

### Fast and Persistent

Three alternating `astra/low` runs each on a 500-word text answer: Standard median 25.0 s, Fast 21.5 s (about 14% less wall time, startup included), similar output length. The six calls together used 4 points of the 5-hour window; the window figure cannot split that between the two. That is too little benefit, at an unknown cost, to select Fast automatically, so **Standard stays the default** and Fast stays a manual `speed` setting. Persistent effort is accepted by the provider but has not been compared on quality, so AUTO does not select it.

## Background jobs

```sh
autorouter job add [--auto-resume] [--dir DIR] [--attempts 3] [--timeout 1800] -- "task"
autorouter job list | show ID | pause ID | resume ID | cancel ID | clear
```

`autorouter-jobs.timer` starts one worker pass a minute; it does nothing until a job exists. Each pass runs at most one job, as `exec` under the usual workspace sandbox with no approvals granted. States: `queued`, `running`, `paused`, `provider_exhausted`, `completed`, `failed`, `cancelled`. At a spent window queued jobs are parked with the reset time and no inference is requested; after the reset only `--auto-resume` jobs continue, in the same conversation. A job interrupted mid-run is paused, never replayed. Failures are not retried. Pausing a running job is not supported; cancel it. There is no token budget per job, only attempts and time.

## RC4 test evidence

14 runtime and core Rust tests and 8 TUI tests with strict Clippy; 184 Python tests (4 skipped) and 16 ledger tests; the routing fixture with the real terminal; seven scheduler scenarios on the real engine; RC1's acceptance suite (reattach p95 7.9 ms, IPC p95 0.79 ms, idle engine RSS 81 MiB); RustSec audit with no advisories; activation and rollback, including the job timer, in a temporary HOME. After activation the watcher and service process trees contained no Python.

Not measured in RC4: authenticated startup, per-session PSS, context assembly and model-switch overhead.

## Where Python still runs

`run`, `fusion`, `fusion-mcp` as registered in host agents, `status`, `doctor`, `learning`, `security`, `install`, the other `autorouter-admin` commands, and the update and evaluation timers.

## Roll back

`~/.local/lib/autorouter/releases/fusion-34c192a/rollback.sh` returns to the earlier RC4 build `8c81559`; running that release's `rollback.sh` then returns to RC3.

---

# 6.2.0-rc.3

RC3 is installed on the Z440 from `77fbd37`. It is a release candidate, not Stable: the Rust migration is incomplete and live validation is recorded below. RC2 sections that follow still describe routing, switching and security unless this section says otherwise.

## Changed since RC2

- **Exhausted window.** The service and interactive sessions start whenever no credit balance could be billed. The relay refuses new turns locally until the reset, with the time remaining, so nothing is retried against the provider. `exec` still fails up front. An account with credits is refused as before. There is no queue that runs a job automatically after the reset.
- **Autostart is enabled** (`autorouter daemon disable` reverses it). The 83 MiB idle footprint is the upstream engine and was accepted provisionally.
- **AUTO chooses effort too.** A saved `high` effort, apparently written during RC1 acceptance, was reset. The old file is `preferences.json.before-rc3` in the Velocity state directory.
- **Routing state is visible.** The terminal shows `AUTO · model effort · Code Mode on · reason` when the choice changes, in addition to the native status line.
- **Short repair requests** ("find the bug and fix it") are no longer treated as routine lookups.
- **Memory MCP is Rust** (`autorouter-memory-mcp`), with the same schema, so the Python watcher shares its index. Enabling embeddings falls back to the Python server.

## Memory server, same machine, 500 synthetic notes

| | Python | Rust |
| --- | --- | --- |
| First index | 414 ms | 139 ms |
| Cold start and search, median / p95 | 57.8 / 64.0 ms | 6.3 / 7.8 ms |
| Warm search, median / p95 | 1.96 / 2.12 ms | 2.12 / 2.73 ms |
| RSS | 20.3 MiB | 8.4 MiB |

## Still in Python

Fusion orchestration, provider scheduling and adapters (including Anthropic and local models), shared task state, context assembly, Fusion's MCP server, execution receipts and resource accounting, the memory watcher, the `autorouter memory`/`knowledge` commands, and the graph, update and evaluation units. No provider blocks porting them. It is unfinished work.

Pre-existing and unfixed: `autorouter-graph.service` fails because installed releases look for a sibling `codex-autorouter` checkout.

## RC3 test evidence

12 runtime and 8 TUI Rust tests with strict Clippy; 183 Python tests (4 skipped) and 16 ledger tests, including differential tests of the two memory servers; the routing fixture on the staged binary with the real terminal, sandbox isolation and exhausted-window cases; RC1's acceptance suite; RustSec audit of the runtime lockfile (88 crates) with no advisories. After activation the service started at an exhausted window with no restarts.

Rollback to RC2: `~/.local/lib/autorouter/releases/fusion-77fbd37/rollback.sh`.

---

# 6.2.0-rc.2

RC2 is installed on the Z440 from `48a7e4e`. It is a **locally validated candidate**: the live provider check is still pending (see [Provider verification](#provider-verification)). Codex began the work and stopped at its usage limit. Claude recovered the uncommitted tree as `d843fb1` and finished it.

## What changed

Codex had written the routing policy (`runtime/src/routing.rs`), a turn-boundary relay (`runtime/src/relay.rs`) and a Python bridge so Fusion can use the same policy. Testing against the real terminal showed that the relay accepted one connection only. The Codex TUI reconnects during startup, so no AUTO session could open. Claude then:

- made the relay serve each terminal connection with its own App Server connection, with a 64 MiB frame limit for saved sessions;
- added model and effort switching inside a running turn;
- capped automatic effort at `max` (it could select `ultra`, which starts parallel agents);
- kept the task level across bare follow-ups such as "go ahead";
- reported the reset time when included usage is exhausted, and let `route explain` work then;
- made `model`, `effort` and `speed` report `AUTO` before a task, without naming a model as active.

## Routing

AUTO is the default when no model is pinned. There is no classifier model call: a deterministic Rust policy reads the prompt and the phase.

| Level | Typical trigger | Preferred family | Effort |
| --- | --- | --- | --- |
| Routine | short find, list, summarize, rename | Luna | low |
| Standard | implementation or unclear scope | Sol (Terra inside the reserve) | medium |
| Difficult | architecture, concurrency, security, research, failed verification | Astra | high |
| Extreme | repeated failures on difficult work | Astra | max |

Families are read from model IDs, and only models the catalog advertises are candidates. Pins for model, effort and speed win. Within a family, recorded failure rate and latency break ties after three samples. The reserve (`autorouter route reserve N`, default 10%) moves Standard work to Terra when little allowance remains. Every turn keeps a receipt: `autorouter route history`.

The prompt matching is a heuristic over English keywords and length. It will misjudge some tasks, and escalation on failure is the correction for that.

## Switching

- **Between turns** the relay sets model and effort on `turn/start`. A new request can de-escalate.
- **Inside a turn**, two unresolved command failures raise the level through the engine's `turn/settings/update` (experimental feature `step_model_switching`). The same conversation continues. The terminal shows an `AUTO switched to …` notice only after the engine reports `applied`. Searches and file reads that exit non-zero do not count, and a later success of a command clears its failures.
- There is no de-escalation inside a turn. Changing the model in the terminal's picker stops AUTO for that thread.
- A switch loses the provider's prompt cache for the earlier context. Its real cost is unmeasured.

`exec` and `agents` choose once at launch. The native status line shows the model and effort in use. It cannot show the `AUTO` or `Code Mode` labels, and `/route` is a shell command (`autorouter route`), since the Codex terminal is used unmodified.

## Architecture and remaining Python

The launcher, router, relay, catalog, preferences and service entry point are Rust. The terminal, sandbox, Code Mode host, tools, sessions and compaction are the pinned Codex 0.177.4 package, unchanged. In AUTO the launcher now stays resident as the relay (3.74 MiB RSS, 0.0% CPU over 30 idle seconds). Without a service it also starts a private App Server per terminal.

**The Rust migration is not complete.** Fusion (multi-provider orchestration, Anthropic and local adapters), memory, MCP and compatibility commands still run in Python. No provider blocks porting them; it is unported work. Native AUTO routes OpenAI models only and never switches provider or billing.

## Security

Both relay sockets live in a private `/tmp` directory that the sandbox denies. The fixture confirms that a model-run command cannot reach them. Connections from another user are dropped. Approval policy, permission profile and subscription checks are unchanged.

## Test evidence (local and scripted provider)

- Rust: 12 runtime tests and 8 TUI tests pass; strict Clippy passes for both.
- `scripts/validate.sh`: 181 tests with 4 skips, plus 16 ledger tests.
- `scripts/test-velocity-routing.py` runs the installed binary and the real engine against a scripted provider: AUTO default, Luna for a listing, Astra for architecture, follow-up hold and de-escalation, mid-turn Sol to Astra with context carried, searches not escalating, exhaustion, `exec`, service routing with detach, sandbox isolation, and prompts typed into the real Codex terminal. Without an artificial pause the switch reached the next sampling step in 5 of 5 runs on loopback; a slower or faster engine could capture that step first, and the switch then applies one step later.
- `scripts/test-velocity-runtime.py`: Code Mode 2 provider round trips against 4 conventional, sandbox denials, detach, stop and crash recovery.
- RustSec audit of both lockfiles: no advisories.
- Activation and rollback rehearsed in a temporary HOME.

`cargo fmt --check` still fails on the unchanged legacy TUI files.

## Performance

Receipt: [velocity-rc2-z440.json](../benchmarks/perf/velocity-rc2-z440.json).

| Target | Measured | Met |
| --- | --- | --- |
| Warm reattach below 50 ms | p95 9.03 ms | yes |
| IPC p95 below 5 ms | 0.78 ms | yes |
| Idle service CPU below 0.5% | 0.08% over 120 s | yes |
| Idle service RSS below 50 MB | 82.9 MiB | no |
| Extra idle session below 10 MB | about 1 MiB from 1 to 10 sessions | yes |
| TUI startup below 100 ms | RC1 live: 2.67 s; not remeasured | no |

`version` (3.2 ms) and warm `models` (3.1 ms) match RC1. The 50% harness-overhead target against the 6.0 baseline was not evaluated for RC2 beyond these.

## Not measured: intelligence per compute

The comparison of direct Astra, per-task routing, mid-task routing, Fusion, Code Mode off and RC1 has **not been run**. Scripted responses cannot show correctness or token savings, so RC2 makes no claim that routing improves either. To run it, fix a task set (localized repair, multi-file change, compile failure, debugging, design, tool-heavy test) with a verification command each; run every arm in a fresh copy with identical permissions, using `-m gpt-6.3-astra` for the direct arm; record pass rate, wall time, `turn.completed` token usage and `route history`; repeat each at least three times.

## Persistent service

`persist on|off`, `jobs`, `attach`, `pause`, `stop` and `resume` work as in RC1. The service refuses to start while included usage is exhausted (three attempts, then it stays stopped), so that unattended work cannot spill into credits. **Autostart stays disabled** because the memory target is missed. `autorouter daemon enable` turns it on and `daemon disable` off. Provider-native Persistent effort remains unverified and AUTO never selects it.

## Provider verification

Pending. The catalog, entitlement and usage reads are live. No RC2 inference has run against OpenAI; the 5-hour window was exhausted. `scripts/test-velocity-routing.py --live <codex> <runtime>` runs two small turns, including a forced escalation.

## Install and roll back

```sh
scripts/activate-fusion-release.sh --stage <rev>
scripts/activate-fusion-release.sh --switch <rev>
~/.local/lib/autorouter/releases/fusion-48a7e4e/rollback.sh   # back to RC1
```

Note: this machine's saved preference pins effort `high`, so AUTO currently chooses the model but not the effort. `autorouter effort auto` releases it.

---

# Historical: 6.2.0-rc.1 (Codex's report)

Velocity is installed on the Z440 from `849e58e` on `velocity/rust-runtime`. The previous launcher was AutoRouter 6.0.0-rc.1, built from `6775788`. The tag `velocity/baseline-6.0.0-rc.1` identifies that source. The candidate includes the fixes through `76139b9` and uses an independently staged Codex 0.177.4 Linux package checked against its published SHA-256. [Codex 0.177.4 release](https://github.com/openai/codex/releases/tag/rust-v0.177.4)

## Runtime and operation

- The Rust launcher uses bounded Tokio IPC to read capabilities, authenticate, select a model, and check subscription limits. Its coding terminal, sandbox, Code Mode host, tool execution, and session store use the upstream Rust Codex runtime. The launcher leaves the original Codex installation and credentials in place. [Codex App Server](https://developers.openai.com/codex/app-server/)
- `autorouter models` shows the authenticated App Server catalog, with a private 15-minute cache. `autorouter models refresh` bypasses Velocity's cache. Codex may still use its own catalog cache or a bundled catalog. Catalog inspection alone provides no proof of successful inference. [OpenAI model-discovery guidance](https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference)
- `autorouter model auto` prefers the exact Astra ID when listed. Explicit selections are validated and take precedence. On the Z440, Velocity has its own automatic selection and High effort preferences. The separate Codex configuration still selects Sol. `autorouter effort auto` restores the selected model's advertised default. `autorouter speed standard` selects Standard.
- Code Mode is enabled at native startup when the pinned package includes the host. `autorouter code` reports the request and host availability. `autorouter code inspect SESSION` reports item types, statuses, and exit codes from the latest saved turn on the App Server. Full tool records remain in native session history. `autorouter code off` requires a model that supports conventional tools for subsequent coding work. Astra advertises `code_mode_only`.
- `autorouter persist on` starts the private Unix-socket user service. `autorouter jobs` lists its loaded sessions. `autorouter attach SESSION` reopens a session. Closing the terminal detaches it. `autorouter pause SESSION` pauses an active goal and interrupts its current turn. `autorouter stop SESSION` also clears and verifies cleanup of its background terminals. `autorouter resume SESSION` opens saved history and preserves goal state. Use the native goal controls to resume a paused goal.
- `autorouter persist off` stops the server. `autorouter daemon enable` opts into login startup. It is disabled on the Z440. Native goal state and budgets belong to Codex. The launcher adds no autonomous task loop or separate per-job time and tool accounting layer. Provider retries, session history, and context compaction remain Codex responsibilities.
- `autorouter fusion` opens the event-driven Ratatui frontend. Managed Fusion tasks, multi-provider routing, MCP, Obsidian, and compatibility integrations still use Python. They keep their existing storage and authorization paths. The Velocity Rust catalog covers OpenAI. The Fusion provider view remains responsible for model discovery on the other adapters.

The native path requires ChatGPT authentication and confirmed included usage when launching. It strips API-key and endpoint overrides and does not fall back to API inference. This preflight observes account limits at launch. Codex enforces provider limits during the session. Tool commands use a workspace-only profile, default to closed network access, and route escalation to the user. Configured MCP servers have independent permissions. [Codex permission profiles](https://learn.chatgpt.com/docs/permissions)

## Model and test evidence

The authenticated catalog advertised nine entries, including `gpt-6.3-astra` with text, image, and audio input and low, medium, high, xhigh, max, ultra, and persistent effort. It advertised Fast as service tier `priority`. The Codex catalog reported a 272,000-token base window, an 872,000-token override ceiling, and 258,400 usable tokens by default. Codex's default compaction calculation gives 244,800 tokens for that base window. [Pinned Codex context calculation](https://github.com/openai/codex/blob/rust-v0.177.4/codex-rs/protocol/src/openai_models.rs)

- Live ChatGPT inference selected Astra explicitly, read a synthetic workspace file, and returned its exact contents in 11.07 seconds. The turn reported 28,335 input tokens, of which 23,552 were cached, and 53 output tokens. The stream also had a nonfatal error item. Fast and provider Persistent reasoning were discovered and were not exercised live.
- The deterministic provider fixture checked both tool modes, the workspace read and write, the denied read through a symlink, and the denied write outside the workspace. It also checked concurrent attachments, detach with a running process, stop cleanup, and saved history after a server crash.
- Portable regression ran 179 tests with 4 existing skips, plus 16 ledger tests. Both Rust crates passed their 8 tests, strict Clippy, and optimized builds. RustSec database `9af89d8` reported no advisories for the two project lockfiles. The new source is formatted. The unchanged legacy TUI files retain their existing formatting.
- The installed launcher passed model discovery and the subscription preflight. The installed user service reached running state, served its jobs query through a mode 0600 socket, and stopped with autostart disabled. An isolated rollback test restored all three prior launcher symlinks and rejected a second stale invocation.
- The Fusion terminal passed all 31 checks in a 120×40 PTY, including a 6,500-byte burst, an 81,000-byte paste, resize during a running task, interruption, resume, and diff review. The event loop batches queued keystrokes to keep long input bursts from repainting once per character.

## Measured performance

The [benchmark receipt](../benchmarks/perf/velocity-z440.json) records same-host median and p95 timings. Warm `models` decreased from 425.74 to 3.17 ms median. The local `version` command decreased from 37.46 to 3.01 ms. The `run --help` entry still imports Python and decreased from 123.66 to 103.62 ms. The 3,000-file fixture's cold index build decreased from 12,765.99 to 806.01 ms. Its repository search decreased from 265.31 to 168.52 ms. These are release-to-release measurements, including inherited Fusion indexing improvements through `76139b9`.

The local Code Mode fixture used the same correctness checks in both cases. Code Mode used two provider round trips versus four for conventional tool calling. Median fixture completion dropped from 383.10 to 336.76 ms across five runs. These are scripted responses with synthetic token counts. Live token savings and general coding throughput are unmeasured.

App Server request latency was 0.30 ms median and 0.71 ms p95. Warm reconnection and session resume were 8.17 ms median and 10.69 ms p95. Fixture idle process RSS was 81.29 MiB, above the 50 MB target. The three-second idle CPU sample was 0.67% of one core, above the 0.5% target. RSS with 1, 5, and 10 loaded sessions was 118.81, 122.87, and 125.65 MiB respectively. The first authenticated native PTY reached idle in 2.67 seconds, above the 100 ms startup target.

## Install and roll back

```sh
scripts/activate-fusion-release.sh --stage 849e58e
scripts/activate-fusion-release.sh --switch 849e58e
```

Activation preserves the previous launchers. To restore them on the Z440, run `~/.local/lib/autorouter/releases/fusion-849e58e/rollback.sh`. Shutdown of Velocity's user service during rollback closes its active native jobs. Session history and credentials remain in their normal stores.

## AUTO against plain Codex (2026-12-15)

`scripts/benchmark-front.py`, rows in `benchmarks/front-6.2.1.jsonl`: six small tasks, 3 repetitions,
hidden checks. Plain Codex ran as configured on the test machine (gpt-6.2-sol, xhigh, fast tier);
AUTO chose gpt-6.1-sol, medium, default tier. Both passed 18 of 18.

| | plain Codex | AutoRouter AUTO |
|---|---|---|
| median time | 23.0 s | 22.6 s |
| output tokens | 16,306 | 9,471 |
| input tokens, total | 1,865,876 | 1,287,143 |
| input tokens, uncached | 150,634 | 143,848 |

Output was 42% lower and total input 31% lower; uncached input and time were about the same. The
two arms differ in model, effort, service tier and base prompt, so this does not show which of
those caused it, and it makes no claim about cost, allowance or quality. The `commands` field in
the recorded rows counts each command twice.
