# Native migration inventory and continuation record

State at 6.2.0-rc.4, installed build `d241e0c` (2026-12-13). Line counts are Python source. "Tests" is the number of test files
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
| `fusion` | 1635 | 12 | orchestration, budgets, receipts, scheduling | `run`, `fusion` |
| `fusion_cli` | 1023 | 10 | operator CLI and controls | `run`, `status`, `doctor` |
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

1. ~~Black-box harness~~ and ~~provider adapters~~: done.
2. **Extend the oracle before the next port:** agentic (`investigate`) fixtures with tool calls,
   multi-repository workspaces, cancellation and crash recovery, publication journals, `fusion-mcp`.
3. **Task state first among the ports.** The state JSON is what every other command reads. Define it
   in Rust, then prove it round-trips each state file the oracle produces byte for byte.
4. Orchestration is one switch, not leaves: `integrity`, `fusion_protocol`, `fusion_plan`,
   `fusion_policy` (resource accounting), `fusion_git`, `fusion_workspace` and `fusion` call each
   other in process, so a Rust leaf alone would never run. Port them behind `run` for the oracle's
   scenarios, fall back to Python for anything outside them, and widen scenario by scenario.
5. Then `fusion_agent`, `fusion_mcp`, `fusion_service`, `fusion_cli`, and the administrative commands.

Cross-provider phase changes must keep explicit provider authorization and never enable API billing.

## The parity oracle

`scripts/fusion-oracle.py` drives `run` and `handoff` as commands with the offline mock provider: ten
scenarios, sixteen commands. It records exit codes, JSON output, receipts, branches, published content
and the working tree in `tests/oracle/fusion.json`. A candidate passes with
`scripts/fusion-oracle.py compare --impl <command>`. The installed `autorouter` matches it, and it
catches an always-passing verifier and miscounted usage.

It normalizes identifiers, object names and timing fields. It does **not** yet cover: the OpenAI,
Anthropic or local adapters; `fusion-mcp` and the TUI backend; agentic (`investigate`) fixtures;
multi-repository workspaces; cancellation and crash recovery; publication journals. Add a scenario for
each before porting it.
