# Native migration inventory and continuation record

State at 6.2.0-rc.4 (2026-12-13). Line counts are Python source. "Tests" is the number of test files
that reference the module.

## Migrated: production entry point is Rust

| Was | Now | Parity evidence |
| --- | --- | --- |
| `mcp.py` (153) memory MCP server | `runtime/core` `mcp` | `tests/test_native_memory.py` differential |
| `memory.py` (310) index and search, as used by MCP and watcher | `runtime/core` `memory` | same, shared database |
| `memory_watch.py` (94) `memory watch` | `runtime/core` `watch` | edit, new folder, delete |
| `graph.py` (206) `graph`, `knowledge search` | `runtime/core` `graph` | differential retrieval, unit tests, live unit run |
| new | `runtime/src/jobs.rs` `job` | `scripts/test-velocity-jobs.py` |

The Python files above stay: Fusion and the CLI still import them. Delete each with its last importer.
When embeddings are enabled, the MCP server, watcher and `knowledge search` fall back to Python.

## Still Python in production

| Module | Lines | Tests | Responsibility | Reached by |
| --- | --- | --- | --- | --- |
| `fusion` | 1635 | 12 | orchestration, budgets, receipts, scheduling | `run`, `fusion` |
| `fusion_cli` | 1023 | 10 | operator CLI and controls | `run`, `status`, `doctor` |
| `providers` | 616 | 11 | OpenAI, Anthropic, local adapters | Fusion |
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

No provider blocks this work. It is unported.

## Continuation order for Fusion

1. **Black-box harness first.** Existing Fusion tests import Python internals, so they cannot check a
   Rust port. Drive `autorouter run` with the built-in mock provider and record plan, staged diff,
   receipts, budgets and exit status for each scenario. That record is the parity oracle.
2. Leaves: `integrity`, `state`, `fusion_protocol`, `fusion_plan`, `fusion_policy` (resource accounting).
3. Repository side: `repo_index`, `fusion_git`, `fusion_toolchain`, `fusion_workspace`, `fusion_agent`.
4. Providers: OpenAI (reuse `rpc.rs`), then Anthropic CLI, then local. Each behind one trait, added when
   the second adapter lands.
5. `fusion` orchestration, then `fusion_mcp`, `fusion_service`, `fusion_cli`.
6. Switch `run` and `fusion` in `main.rs` only when the oracle matches. Keep the Python path selectable
   for one release.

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
