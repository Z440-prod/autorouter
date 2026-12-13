# Infrastructure handover for PROJECT FORGE

State as of Velocity 6.2.0-rc.3 (2026-12-13). Forge has not been started. Everything lives in the
single binary crate `runtime/`; nothing has been split into a library yet. Split when Forge is the
second consumer, so the interface is shaped by a real caller.

## What Velocity owns, and what it borrows

The coding engine is **not** ours. Sandbox, permission enforcement, tool broker, Code Mode, session
store, compaction, repository tools and MCP *client* are the pinned Codex 0.177.4 package, driven
through its App Server protocol. Forge can reuse them the same way, but cannot lift them out as
Rust components.

| Component | Where | Reusable as is | Coupling to remove |
| --- | --- | --- | --- |
| Private state store (0700 dir, atomic bounded JSON) | `registry.rs` `State` | yes | move to its own module |
| JSON-RPC client over private Unix socket or stdio | `rpc.rs` | mostly | `initialize` payload and error text are Codex's |
| Memory index (FTS5, secret filter, symlink refusal) | `memory.rs` | yes | depends only on the `Result` alias |
| Graph retrieval with source freshness checks | `graph.rs` | yes | Graphify file format |
| Read-only MCP server | `mcp.rs` | yes | tool list is AutoRouter's |
| Demand assessment and receipts | `routing.rs` `Demand`, `Receipt` | yes | English keyword heuristic |
| Model selection | `routing.rs` `select` | no | `family()` reads OpenAI ID suffixes |
| Relay: per-turn and mid-turn switching | `relay.rs` | no | Codex protocol throughout |
| Catalog, entitlement and spend checks | `registry.rs` | no | ChatGPT only |
| Daemon | systemd unit plus `server()` in `main.rs` | pattern only | the daemon *is* the Codex App Server |
| Benchmark harness with hidden verifiers | `scripts/benchmark-intelligence.py` | yes | arm commands |
| Scripted-provider end-to-end fixture | `scripts/test-velocity-routing.py` | yes | Responses API events |

Not available in Rust: multi-provider orchestration, task scheduling, resource budgets, the job
queue, context assembly and the Anthropic and local adapters. They are Python (`fusion*.py`,
`providers.py`, `universal.py`).

## Interfaces

```rust
Memory::open(vault, database)?.ensure_current()?;          // then search(query, limit, folder), status()
graph::query(source_root, index_dir, topic) -> Value;      // never errors; reports a status
State::open(dir)?.load::<T>(name)?; .save(name, &value)?;  // private, bounded, atomic
Demand::assess(objective, phase, failures);                // -> level
routing::select(catalog, prefs, &demand, remaining, history, previous) -> Receipt;
```

Out of process: `autorouter memory-mcp` (MCP over stdio) and `autorouter route-phase` (JSON on stdin:
`catalog`, `preferences`, `objective`, `phase`, `failures`, `remaining`; prints a receipt). The
Python Fusion runtime already uses `route-phase`, which is the working integration example
(`adaptive_phase` in `src/autorouter/fusion.py`).

## Security assumptions to carry over

- State and sockets are private to the user; peers are checked by UID.
- Control sockets must sit where the tool sandbox cannot read them. The fixture proves this for `/tmp`
  under the workspace profile; re-prove it for any other profile.
- Retrieved notes and graph rows are data. Symlinks are refused, and a graph edge is reported only
  while its cited source still matches.
- Never bill silently: gate on whether credits could be spent, separately from whether allowance is left.
- Announce a model switch only after the engine acknowledges it.

## Lessons that should shape Forge

- Test against the real client. A scripted client passed while the real terminal could not connect.
- Separate "service is up" from "provider will answer"; conflating them broke the daemon.
- Differential tests against the old implementation made the memory port safe to switch.

## Recommended architecture

A library crate (state, ipc, memory, graph, receipts, policy traits), a provider crate per backend,
and binaries for the daemon and clients. Own the daemon protocol, so sessions, budgets and queued work
do not depend on one vendor's App Server. Add a trait only when a second implementation exists.

## Known limitations

See [velocity.md](velocity.md). Benchmark evidence is in `benchmarks/perf/`; no result there yet shows
that routing improves correctness or saves tokens.
