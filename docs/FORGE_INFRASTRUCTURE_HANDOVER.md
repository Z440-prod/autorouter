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

## Reuse now: `autorouter-providers` (`runtime/providers`)

Kept separate from the core because it is the only vendor-specific crate. It depends on neither the
core nor the runtime.

```rust
pub trait Provider {
    fn status(&mut self, models: bool, host: &mut dyn Host) -> Result<Value, ProviderError>;
    fn models(&mut self, host: &mut dyn Host) -> Result<Value, ProviderError>;
    fn run(&mut self, turn: &Turn, host: &mut dyn Host) -> Result<Reply, ProviderError>;
}
pub trait Host {                       // implemented by the orchestrator
    fn event(&mut self, event: Value);
    fn usage(&mut self, usage: &Map<String, Value>);
    fn tool(&mut self, params: &Value) -> (bool, String);
    fn poll(&mut self) -> Result<Option<String>, Cancelled>;   // steer or stop
}
```

A complete caller, for a loopback model:

```rust
struct Quiet;
impl Host for Quiet {
    fn event(&mut self, _: Value) {}
    fn usage(&mut self, _: &Map<String, Value>) {}
    fn tool(&mut self, _: &Value) -> (bool, String) { (false, "no tools".into()) }
    fn poll(&mut self) -> Result<Option<String>, Cancelled> { Ok(None) }
}

let mut model = Local::new("http://127.0.0.1:11434/v1")?;
let reply = model.run(&Turn {
    prompt: "Reply with JSON", schema: &json!({"type": "object"}), model: "qwen3", effort: None,
    max_output: 512, thread: None, timeout: Duration::from_secs(120),
}, &mut Quiet)?;
```

`Anthropic::from_env()` bills an API key, so the caller must obtain the paid opt-in first.
`OpenAi::new(binary, "app-server", timeout)` refuses any turn that could spend credits.

Out of process, the same adapters speak JSON lines through `autorouter-runtime provider`: one request
object per line; `event`, `usage` and `tool` lines come back, `steer`, `cancel` and tool answers go
in; `ok` or `error` ends the request. `src/autorouter/providers_native.py` is a working client.

## Reuse now: `autorouter_core::task`

Durable task state, its SQLite store and provider usage accounting.

```rust
let mut store = Store::open(&directory.join("tasks.sqlite"))?;
let mut task = store.get(id)?;                       // unknown keys survive the round trip
task.status = TaskStatus::Paused;
store.save(&task, "finished", &json!({}))?;          // snapshot + journal in one transaction
let spent = task.accounted_tokens();                 // unreported usage counts its reservation
let usage = totals(task.attempts.iter());            // unreported values stay null
```

The execution loop (`runtime/src/fusion/`) is not yet a library: it routes through the runtime's
`routing` and `registry` modules, which move to the core together with the agentic path. Its sandbox
(`fusion/git.rs`: `verification_argv`, `verify`, `Project`, `Staging`) is the next candidate.

## Still inside the application

| Component | Where | What would have to change to share it |
| --- | --- | --- |
| Mediated tool workbench | `fusion/workbench.rs`, `fusion/toolchain.rs` | depends on `fusion/git.rs` and the secret patterns in `fusion/protocol.rs`; move those three together |
| Sandbox, staging, publication | `fusion/git.rs` | returns the application's `Fail`; give it its own error |
| Job scheduler | `jobs.rs` | takes two injected functions: "is allowance available" and "run this task" |
| Demand assessment, receipts | `routing.rs` | move `Demand` and `Receipt`; `select` reads OpenAI ID suffixes |
| IPC client | `rpc.rs` | `initialize` payload and messages are Codex's |
| Relay, daemon | `relay.rs`, `main.rs` | Codex protocol throughout |
| Benchmark and fixtures | `scripts/` | arm commands and Responses events |

Orchestration, accounting, verification and agentic execution now run in Rust inside the application.
Admission, context assembly and the persistent repository index do not; see
[native-migration.md](native-migration.md).

### The workbench interface

```rust
let mut bench = Workbench::new(vec![("main".into(), Project::new(&root, &base)?)],
    &task_directory, &state_root, Options { writable, rules, toolchains, origins, persist: true })?;
let catalogue = workbench::specs();                     // give to the provider's `tools`
let (ok, text) = bench.call(name, &args, exhausted, pressure)?;  // errors are model-visible text
let ran = bench.run(&argv, seconds, &log, "main", true)?;        // sandboxed check, receipt + output
```

One thread owns the workbench. Providers run elsewhere and send `Message::Tool(params, reply)` to
it (`fusion/provider.rs`), so budget checks and overlay persistence need no locks. The overlay is on
disk before the model hears that an edit happened. `autorouter-runtime fusion-tools` drives the
workbench from a JSON request and is what the contract tests use.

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
