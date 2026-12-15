# Native migration inventory and continuation record

State on `velocity/rc3` (2026-12-14), release 6.2.0. Line counts are Python source. "Tests" is the number of test files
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

## Python that remains

Ordinary production use runs the Rust binary: the terminal, `run`, Fusion, `fusion-mcp`, `handoff`,
provider status, administration, the memory watcher and MCP server, the graph service and all four
timers. Python is kept for these, each on purpose:

| What | Why it stays |
| --- | --- |
| `learning`, `routing decisions` and usage reports | read telemetry of the legacy patched engine, which the pinned package does not produce |
| `doctor --native`, `memory doctor`, `autorouter-admin run/task/routes` | inspect or drive the legacy engine's plugins and hooks |
| `run --help` | prints the argparse text; execution is native |
| `update stage`, `activate`, `rollback` | manual maintenance of the legacy patched engine |
| embeddings, when enabled | optional; no provider is configured |
| `classic`, the plain interface | fallback when the terminal frontend is absent |
| `AUTOROUTER_NATIVE_FUSION=0`, `AUTOROUTER_NATIVE_PROVIDERS=0` | compatibility switches back to the Python implementation |
| benchmarks, evaluation harnesses and test scripts | development tooling |

`doctor` also starts `python3` once, only to report its version. Delete a module with its last importer.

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
7. ~~Claude roles, the terminal backend (`fusion`, `tui`), `fusion-mcp`, `handoff`~~: done, with
   differential tests (`tests/test_native_service.py`, `test_native_mcp.py`, the Claude role tests in
   `test_native_fusion.py`). Claude roles only create assignments for your own session; AutoRouter
   starts no Anthropic inference for them.
8. ~~`control`, `publication`, `fusion-workspace`, `disconnect`, `connect local --url`~~: done
   (`tests/test_native_admin.py`).

9. ~~Administration and timers~~: done (`fusion/ops.rs`, `fusion/hosts.rs`, `maintenance.rs`),
   compared with Python in `tests/test_native_ops.py`. Sign-in still goes through the official
   clients; no authentication protocol is implemented here.

Intentional differences in administration: `update check` and `update automatic` only report a newer
upstream release and never download or build; the model probe refuses to run when usage could be
billed; `autorouter handoff anthropic TASK --node NODE --reassign` returns an abandoned claim to the
queue.

Intentional differences from Python in the native loop:

- A tool argument of the wrong type is refused. Python iterates a string `argv` character by character.
- A signal kills a running tool command at once. Python waits for it to finish and logs its receipt.
- `find_symbol` indexes in memory and does not write the per-commit index cache.

Fixed in both implementations: a task that published a branch and then paused could not be resumed.
A later publication now adds a commit on top of what this task published. A branch at any other commit,
or checked out in a worktree, is refused and left alone. The published commit can therefore differ
from `integration.commit` while holding the same tree.

Cross-provider phase changes must keep explicit provider authorization and never enable API billing.

## Context overhead

Each native attempt records what its prompt was made of. The only live sample so far is one two-turn
OpenAI task: AutoRouter's own prompt held 3,638 bytes of tool declarations, under 550 bytes of
instructions and tool results, and no repeated evidence, against 12,369 and 20,294 reported input
tokens per turn. Most input is therefore outside what AutoRouter composes (the engine's own
instructions and turn history), and these counts cannot split it further. No duplication worth
removing showed up, so no context optimization is switched on. Collect more tasks before changing
anything.

## Installed state

6.2.0 is described in [velocity.md](velocity.md). `8a4e797` remains on disk as the recovery point.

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
