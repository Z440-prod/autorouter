# Native migration inventory and continuation record

State on `velocity/rc3` (2026-12-13); the installed build is `115c309`. Line counts are Python source. "Tests" is the number of test files
that reference the module.

## Migrated: production entry point is Rust

| Was | Now | Parity evidence |
| --- | --- | --- |
| `mcp.py` (153) memory MCP server | `runtime/core` `mcp` | `tests/test_native_memory.py` differential |
| `memory.py` (310) index and search, as used by MCP and watcher | `runtime/core` `memory` | same, shared database |
| `memory_watch.py` (94) `memory watch` | `runtime/core` `watch` | edit, new folder, delete |
| `graph.py` (206) `graph`, `knowledge search` | `runtime/core` `graph` | differential retrieval, unit tests, live unit run |
| new | `runtime/src/jobs.rs` `job` | `scripts/test-velocity-jobs.py` |
| `providers.py` OpenAI (app-server and exec), Anthropic, local, as used by `run`, `connect`, `status`, `doctor` and Fusion | `runtime/providers`, reached through `autorouter-runtime provider` | `tests/test_native_providers.py` differential, `scripts/test-velocity-providers.py` production path, one live turn |

`providers.py` stays: it holds the shared types, the mock fixture provider and the fallback that
`AUTOROUTER_NATIVE_PROVIDERS=0` selects. `engine.py`, `learning` and the TUI service still use
`rpc.py`, a separate client that is not part of the adapter contract.

The Python files above stay: Fusion and the CLI still import them. Delete each with its last importer.
When embeddings are enabled, the MCP server, watcher and `knowledge search` fall back to Python.

## Still Python in production

| Module | Lines | Tests | Responsibility | Reached by |
| --- | --- | --- | --- | --- |
| `fusion` | 1635 | 12 | orchestration, budgets, receipts, scheduling | `fusion`, `handoff`, `run` fallback |
| `fusion_cli` | 1023 | 10 | operator CLI and controls | `status`, `doctor`, `run` fallback |
| `fusion_agent` | 563 | 5 | mediated repository access | Fusion |
| `fusion_mcp` | 536 | 5 | Fusion MCP server | `fusion-mcp` (registered in host agents) |
| `engine` | 511 | 2 | portable routing engine | hooks, CLI |
| `cli` | 487 | 4 | admin CLI, paths, doctor | `autorouter-admin` |
| `fusion_service` | 432 | 6 | TUI backend | `fusion` |
| `native` | 343 | 8 | compatibility command dispatch | all legacy commands |
| `fusion_git` | 307 | 6 | isolated staging and verification | Fusion |
| `updater` | 297 | 1 | staged upstream updates | update timer |
| `local_service` | 284 | 2 | local llama.cpp lifecycle | `local` |
| `fusion_preflight` | 283 | 1 | deterministic pre-inference work | Fusion |
| `rpc` | 274 | 5 | synchronous App Server client | providers, engine |
| `fusion_workspace` | 245 | 2 | repositories and publication | Fusion |
| `learning` | 220 | 3 | verified observations | `learning` |
| `fusion_policy` | 212 | 3 | routing estimates and resource accounting | Fusion |
| `universal` | 210 | 2 | host-independent services, grants | hosts, Fusion |
| `repo_index` | 196 | 2 | per-commit repository index | Fusion |
| `fusion_intent` | 194 | 2 | request classification | Fusion |
| `hosts` | 191 | 3 | host registration | `install`, `serve` |
| `fusion_toolchain` | 179 | 1 | verifier toolchains | Fusion |
| `fusion_protocol` | 146 | 2 | task graphs and receipts | Fusion |
| `evaluation` | 134 | 1 | bounded capability probe | evaluation timer |
| `fusion_admin` | 103 | 0 | provider and local admin | `claude`, `local` |
| `routing` | 102 | 5 | portable recommendation | engine, hosts |
| `security` | 97 | 6 | AgentShield scan | `security` |
| `fusion_plan` | 82 | 2 | decomposition and effort policy | Fusion |
| `telemetry` | 81 | 1 | routing evidence from logs | `learning` |
| `integrity` | 75 | 1 | truncation receipts | Fusion |
| others (`speed`, `integrations`, `embeddings`, `local_assist`, `fusion_memory`, `state`, `fusion_tui`) | 371 | | | |

No provider blocks this work. The rest is unported.

## Continuation order for Fusion

1. ~~Black-box harness~~, ~~provider adapters~~: done.
2. ~~Task state, store and accounting~~: done. `status TASK` and `fusion-history` are native by
   default (`AUTOROUTER_NATIVE_FUSION=0` restores Python).
3. ~~Execution loop for `single`, `parallel`, `delegated` and `consensus`~~: done behind
   `AUTOROUTER_NATIVE_FUSION=1`. Python admits the task, then `autorouter-runtime fusion-execute`
   plans, calls providers, stages, verifies, publishes, reviews and summarizes.
   `tests/test_native_fusion.py` runs both loops from identical repositories and compares reports,
   provider request bodies, the event journal and published diffs.
4. ~~The `agentic` strategy~~: done behind `AUTOROUTER_NATIVE_FUSION=1`. Mediated tools
   (`fusion/workbench.rs`), toolchain mounts, dependency preflight, investigate/implement/repair,
   multi-repository verification and publication (`fusion/run/agentic.rs`). Escalation from a blocked
   one-shot worker happens in process. Evidence: `tests/test_native_workbench.py` (identical call
   sequences on both workbenches), agentic scenarios in `tests/test_native_fusion.py` through the real
   entry point, including the official-client tool protocol, SIGKILL and SIGINT during a command, and
   one live `gpt-6-luna` task (verified and published, 25k tokens).
5. ~~Admission~~: done, and native is the default. `autorouter run` is parsed, classified, admitted and
   executed by the Rust binary (`fusion/admit/`) without starting Python.
   `tests/test_native_admission.py` compares task records, journals, output and errors with Python
   admission. `AUTOROUTER_NATIVE_FUSION=0` restores Python; `AUTOROUTER_TRACE_ADMISSION=1` names the
   backend used and why.
6. ~~Read-only diagnostics, memory and skills in one-shot workers, local-first, the split view~~: done.
7. **Next:** Claude roles (they need the assignment store in `fusion_mcp`), then `fusion-mcp`, the TUI
   backend and the administrative commands.

Still served by Python through the fallback: `run` with `--claude`, an objective that asks for Claude,
`--help`, `AUTOROUTER_NATIVE_PROVIDERS=0`, and unknown providers or strategies.

Intentional differences from Python in the native loop:

- A tool argument of the wrong type is refused. Python iterates a string `argv` character by character.
- A signal kills a running tool command at once. Python waits for it to finish and logs its receipt.
- `find_symbol` indexes in memory and does not write the per-commit index cache.

Fixed in both implementations: a task that published a branch and then paused could not be resumed.
A later publication now adds a commit on top of what this task published. A branch at any other commit,
or checked out in a worktree, is refused and left alone. The published commit can therefore differ
from `integration.commit` while holding the same tree.

Cross-provider phase changes must keep explicit provider authorization and never enable API billing.

## Installed state and continuation point

`115c309` is installed; roll back with
`~/.local/lib/autorouter/releases/fusion-115c309/rollback.sh`, which restores `d241e0c`. It has not
been promoted to Stable and nothing was pushed.

Checked before the switch: Python and ledger suites, Rust and TUI tests, strict Clippy, formatting,
`cargo audit` on both lockfiles, the oracle on both implementations, the provider, routing and job
scripts, an install and rollback rehearsal in an isolated HOME, one live OpenAI task, and `execve`
traces of a fixture run and the live run (no AutoRouter Python module executed).

Python still runs in production for: `run` with Claude roles (or an objective asking for Claude),
`fusion` and its TUI backend, `fusion-mcp`, `handoff`, the administrative commands, and the
`autorouter-evaluation` and `autorouter-update` timers.

Next: Claude roles. Port the assignment store from `fusion_mcp.py`, then remove `Claude roles` from
`admit::unported`, `admit::unsupported` and `fusion_native.unsupported`, with a differential test in
`tests/test_native_admission.py`. After that, `fusion_mcp`, `fusion_service`, then `cli` and the
reading commands of `fusion_cli`.

The native loop records context measurements on each attempt under `context`. No context optimization
has been switched on.

## The parity oracle

`scripts/fusion-oracle.py` drives `run` and `handoff` as commands with the offline mock provider: ten
scenarios, sixteen commands. It records exit codes, JSON output, receipts, branches, published content
and the working tree in `tests/oracle/fusion.json`. A candidate passes with
`scripts/fusion-oracle.py compare --impl <command>`. The installed `autorouter` matches it, and it
catches an always-passing verifier and miscounted usage.

It normalizes identifiers, object names and timing fields. It does **not** yet cover: the OpenAI,
Anthropic or local adapters; `fusion-mcp` and the TUI backend. Agentic turns, two repositories,
cancellation and crash recovery are covered by `tests/test_native_fusion.py` instead. Add a scenario
before porting anything that neither covers.
