# Infrastructure handover for PROJECT FORGE

State as of Velocity 6.2.0-rc.4 (2026-12-13). Forge has not been started.

## What Velocity owns, and what it borrows

The coding engine is **not** ours. Sandbox, permission enforcement, tool broker, Code Mode, session
store, compaction and MCP client are the pinned Codex 0.177.4 package, driven through its App Server
protocol. Forge can use them the same way but cannot lift them out as Rust components.

## Reuse now: the `autorouter-core` crate (`runtime/core`)

It depends on no model provider and tests on its own (`cargo test -p autorouter-core`).

```rust
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

State::open(dir)?;                      // private 0700 directory
state.load::<T>(name)?; state.save(name, &value)?; state.lock_preferences()?; state.path();

memory::Memory::open(vault, database)?; // .ensure_current()?, .reindex()?, .search(query, limit, folder)?,
                                        // .status()?, .heartbeat()?, .directories()
watch::run(memory)?;                    // blocks; inotify with periodic reconciliation

graph::projects(state, &config, release, home) -> Vec<(name, root, directory)>;
graph::refresh(root, directory, force)?; graph::status(root, directory); graph::query(root, directory, topic);

mcp::Server::new(state_dir, projects, vault)?.serve()?;   // .handle(line), .knowledge(args)
```

## Still inside the application

| Component | Where | What would have to change to share it |
| --- | --- | --- |
| Job scheduler | `jobs.rs` | takes two injected functions: "is allowance available" and "run this task" |
| Demand assessment, receipts | `routing.rs` | move `Demand` and `Receipt`; `select` reads OpenAI ID suffixes |
| IPC client | `rpc.rs` | `initialize` payload and messages are Codex's |
| Relay, daemon | `relay.rs`, `main.rs` | Codex protocol throughout |
| Benchmark and fixtures | `scripts/` | arm commands and Responses events |

Not available in Rust at all: multi-provider orchestration, provider-independent resource accounting,
context assembly, verification and repository indexing. See [native-migration.md](native-migration.md).

The job scheduler is the next extraction, when Forge needs it: the trait should be shaped by that caller.

Out of process: `autorouter memory-mcp` (MCP over stdio), `autorouter route-phase` (JSON in, routing
receipt out; `adaptive_phase` in `fusion.py` is the working example) and `autorouter job`.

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

Depend on `autorouter-core`; add a provider crate per backend and binaries for the daemon and clients.
Own the daemon protocol, so sessions, budgets and queued work do not depend on one vendor's App Server.
Add a trait only when a second implementation exists.

## Known limitations

See [velocity.md](velocity.md). Benchmark evidence is in `benchmarks/perf/`; no result there yet shows
that routing improves correctness or saves tokens.
