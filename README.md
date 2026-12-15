# AutoRouter

![AutoRouter. One intelligent orchestration layer for your AI coding agents.](docs/assets/autorouter.svg)

AutoRouter gives coding agents a shared way to retrieve project decisions, inspect code relationships, and resume work from explicit checkpoints. Each agent keeps its interface, account, model controls, and approvals.

- Run a managed engineering task in one terminal with Codex, an authorized Claude API key, or a local model. Fusion stages proposals in Git worktrees and runs independent checks before publishing a local result branch.
- Search approved Obsidian Markdown with SQLite FTS5, or query Graphify for source-backed code relationships.
- Share task snapshots across authorized agents using local MCP and inspect verification receipts.
- Discover approved skills and get routing recommendations using each host’s own catalog.
- Use the optional native Codex build for Luna-first classification, reasoning selection, and real execution-stage model changes.

## Velocity native runtime

On x86_64 Linux, the Velocity release opens the Rust Codex terminal through a Rust launcher. It discovers models through Codex using your existing ChatGPT sign-in. Code Mode starts enabled. Fusion's managed multi-provider tasks and shared memory remain available.

```sh
autorouter models
autorouter model auto
autorouter
autorouter fusion
```

See the [Velocity release report](docs/velocity.md) for user-service controls, measurements, and rollback.

## AutoRouter Fusion 5.4

5.4.1 fixes budget and checkpoint recovery and adds zero-inference diagnostics: [details](docs/fusion-v541.md).

A terminal harness for engineering tasks on real repositories: Codex agentic turns through mediated tools,
user-run Claude Code subtasks, an optional local model, and independent verification in Bubblewrap.

### Install (Linux)

Needs git, Python 3.11+, [bubblewrap](https://github.com/containers/bubblewrap), and Rust (for the full-screen interface).

```sh
git clone --branch v6.0.0-rc.1 --depth 1 https://github.com/Z440-prod/autorouter.git
cd autorouter && ./install.sh
```

This writes only under `~/.local`. Each release has a `rollback.sh`. Ubuntu 24.04+ may restrict the user
namespaces Bubblewrap needs; verification then fails instead of running unisolated.

### Providers

| Provider | Setup | How it is used |
| --- | --- | --- |
| OpenAI Codex | Install the Codex CLI, `codex login`, `autorouter connect openai` | App Server, your ChatGPT sign-in and its limits |
| Claude Code | Install and sign in to Claude Code, `autorouter claude install` | Only in your own session with `/fusion-task`; never automated through a subscription |
| Anthropic API | `ANTHROPIC_API_KEY` and per-task `--allow-paid` | Off by default; live behaviour unverified |
| Local model | `llama-server` and a GGUF in `~/.local/share/autorouter/local` (or `AUTOROUTER_MODELS`), `autorouter connect local --url http://127.0.0.1:8765/v1` | Loopback only; no weights are shipped or downloaded |

### Use

```sh
cd /path/to/your/project
autorouter fusion               # Fusion full-screen interface in Velocity
autorouter run --budget turbo --toolchain .venv --verify "pytest -q -p no:cacheprovider" "Fix the failing importer"
```

```mermaid
flowchart LR
  UI["Ratatui / CLI"] --> Service["Fusion service: task graph, budget, checkpoints"]
  Service --> Codex["Codex App Server (own shell disabled)"]
  Service --> Local["Local model (experimental)"]
  Claude["Your Claude Code session"] <--> MCP["Fusion MCP"] --> Service
  Codex --> Tools["Mediated tools"] --> Box["Bubblewrap: copies, read-only toolchains, no network"]
  Service --> Verify["Independent verification"] --> Box
  Verify --> Branches["autorouter/fusion/TASK branches, journalled"]
```

A pending Claude assignment, rendered from the real interface with the offline mock provider:

```text
 ◆ AutoRouter Fusion  app@master                           ○ Codex signed out  ◌ Claude native session  ○ Qwen offline
                                                                              │ Providers  ────────────────────────────
   main /tmp/fusion-demo/app at 5f155f1ffb4a · 0 uncommitted         │ ○ OpenAI Codex  signed out
                                                                              │   model not reported
   • checks: python3 -m unittest discover -s tests                            │   none · idle
                                                                              │   no calls yet
   bench /tmp/fusion-demo/bench at 62900e08fbd5 · 0 uncommitted      │   limit not reported
                                                                              │ ◌ Anthropic Claude Code  native session
   /repo /toolchain /check /dirty change this. Unregistered repositories are  │   model not reported
   never read.                                                                │   none · idle
                                                                              │   no calls yet
 › Continue development                                                       │   limit not observable (use /status in …
                                                                              │ ○ Local Qwen  offline
 ◆ Fusion 9a009a47 · paused                                                   │   model not reported
   Strategy agentic · lead mock · mode auto                                   │   none · idle
                                                                              │   no calls yet
   Why: source open-ended objective: exploration through mediated repository  │   limit none (local)
   tools                                                                      │
                                                                              │ Task graph  ───────────────────────────
   ○ claude-security-review anthropic pending                                 │ 9a009a47 agentic · paused
   ✓ implement mock done Implemented                                          │ ○ claude-security-review anthropic pendi
   ✓ investigate mock done Three open items                                   │     after implement
                                                                              │ ✓ implement mock done
   Budget turbo · 6377 of 200.0k reported frontier tokens                     │     after investigate
                                                                              │ ✓ investigate mock done
   Claude assignment claude-security-review is waiting. In your terminal:     │ verification 0/1 passed
                                                                              │
     │ cd /tmp/fusion-demo/app && claude                             │ Activity  ─────────────────────────────
     │ /fusion-task                                                           │ 19:39 task started
                                                                              │ 19:39 plan ready · 2 subtasks
   Recovery: complete the assignment above, then /resume.                     │ 19:39 investigate started
                                                                              │ 19:39 mock reserved for investigate · f…
   Stopped: Waiting for your Claude Code session on: claude-security-review.  │ 19:39 investigate returned a result
   In /tmp/fusion-demo/app run claude and then /fusion-task          │ 19:39 implement started
                                                                              │ 19:39 mock reserved for implement · fix…
 ✕ Task did not complete                                                      │ 19:39 implement returned a result
   Waiting for your Claude Code session on: claude-security-review. In        │ 19:39 claude assigned
   /tmp/fusion-demo/app run claude and then /fusion-task             │ 19:39 finished · paused
                                                                              │
   The task is paused and checkpointed — /resume continues it.                │
                                                                              │
── mode AUTO · lead mock · OFFLINE FIXTURE ─────────────────────────────────────────────────────────────────────────────
›
 Enter send · Alt+Enter newline · / commands · Shift+Tab mode · Ctrl+P palette · Ctrl+K model · Ctrl+A … tokens unknown
```

- [Toolchains, workspaces, budgets, collaboration and measured limits](docs/fusion.md#toolchains-workspaces-budgets-and-collaboration-v54)
- [Interface guide](docs/fusion-user-guide.md) · [Benchmarks](docs/fusion-benchmark.md) · [Evidence](docs/evidence/README.md)

**Limits.** Linux only for verification. Publication across repositories is not atomic. Budgets are checkpoint
targets, not provider-enforced caps. Local-first verified 2 of 6 small fixes. No live Claude session and no live
V5.4 Codex inference has been run.

## Managed Fusion tasks

Install with Python 3.11 or later. Managed code verification uses Linux Bubblewrap and the official provider clients have separate installation and sign-in flows.

```sh
python3 -m venv .venv
. .venv/bin/activate
python -m pip install .
autorouter doctor
autorouter connect openai
cd /path/to/your/git/project
autorouter run --mode auto --file src/counter.py \
  --verify 'python3 -m unittest discover -s tests' \
  'Fix the counter so that zero is a valid starting value.'
```

Fusion reads committed content, records a task ID and publishes verified changes to `refs/heads/autorouter/fusion/<task-id>`. Inspect the branch with `git show autorouter/fusion/<task-id>`. Use `autorouter status --task <task-id>` to view its receipts and `autorouter --resume <task-id>` to continue a checkpoint.

- [Providers, authorization, strategies, controls and configuration](docs/fusion.md)
- [Measured benchmark, reproduction and ANC-Bench adapter](docs/fusion-benchmark.md)
- [Pre-change audit and installed integration inventory](docs/fusion-audit.md)

## Compatibility

| Host | Integration | Routing | Verification |
| --- | --- | --- | --- |
| Codex | Native Rust patch and scoped MCP | Native Luna-first execution switching where the catalog and approvals permit it | Linux native TUI and live authenticated task, focused Rust tests |
| Claude Code | Local plugin with skills, session hook, reviewer and MCP | Recommendation with host model picker | Beta. 2.1.329 loaded skill, agent, hook and MCP on Linux. Authenticated session pending |
| Gemini CLI | Native extension with skill and MCP | Recommendation with host model picker | Beta. 0.70.0 validated, linked, and connected on Linux |
| OpenCode | 1.x local plugin and native MCP | Recommendation with host model picker | Beta. 1.19.6 connected on Linux |
| Cline | Local stdio MCP | Recommendation with host model picker | Beta. 3.0.74 CLI registration and removal, authorized tool call through Cline runtime |

`autorouter hosts` emits the machine-readable capability matrix and executable discovery. See [adapter details](docs/host-adapters.md) and [test evidence](docs/benchmarking.md).

## Quick start

With Python 3.11 or later and one host already installed:

```sh
python -m pip install .
autorouter hosts
cd path/to/a/trusted/project
autorouter workspace --target claude-code --vault /path/to/approved-notes
autorouter install --target claude-code
claude
```

On macOS and Linux, install into an isolated environment with `pipx install .` if the system Python is externally managed. On Windows use an activated virtual environment or pipx and put its scripts on PATH. See [installation and rollback](docs/installation.md).

Ask the agent to use AutoRouter's `knowledge_search` for a specific project decision and confirm the cited note. Tests use the synthetic query “Saturn” against a one-note fixture. See [reproduce the demo](docs/benchmarking.md).

![Claude Code terminal showing the installed AutoRouter skill, reviewer, hook, and connected MCP server.](docs/assets/claude-adapter.png)

## Architecture

```mermaid
flowchart LR
  Codex --- Adapter["Native Codex routing"]
  Claude["Claude Code"] --- MCP["Scoped local MCP"]
  Gemini["Gemini CLI"] --- MCP
  OpenCode --- MCP
  Cline --- MCP
  Codex --- MCP
  MCP --- Core["Portable AutoRouter core"]
  Core --- Notes["Obsidian Markdown and FTS5"]
  Core --- Graph["Graphify index"]
  Core --- State["SQLite task snapshots"]
  Core --- Catalog["Host-specific catalog and skills"]
```

- [Architecture](docs/architecture.md), [core and adapter contract](docs/universal-core.md), [configuration](docs/configuration.md)
- [Routing](docs/model-routing.md), [catalogs](docs/model-discovery.md), [handoffs](docs/task-handoffs.md)
- [Shared memory](docs/memory.md), [Graphify](docs/graphify.md), [skills](docs/skills.md)
- [Security](docs/security.md), [troubleshooting](docs/troubleshooting.md), [roadmap](docs/roadmap.md)
- [Performance](docs/benchmarking.md), [contributing](CONTRIBUTING.md), [changelog](CHANGELOG.md)

AutoRouter is independent software. The optional Rust adapter includes changes to OpenAI Codex under Apache-2.0. Graphify, Obsidian, Ponytail, Agent Skills, ECC, CLI-Anything and REA are independent integrations installed from their own sources. [License](LICENSE) · [Attribution](NOTICE)
