# Infrastructure handover for PROJECT FORGE

State as of Velocity 6.2.0 Stable (2026-12-14). Forge has not been started.

## Stable commit and requirements

Build Forge against commit `8f7f96610a3fa894298e4fe995223be6752fa58c` (release `fusion-8f7f966`).
Pin it; `autorouter-core` and `autorouter-runtime` are path dependencies with no published versions
or API stability promise.

- Rust 1.89 or later, edition 2024 (built here with 1.99.1); use each workspace's `Cargo.lock`.
- Linux x86_64, `git`, and Bubblewrap (tested with 0.9.0) for any sandboxed tool or verification.
- For engine-backed providers, the pinned Codex 0.177.4 package
  (`scripts/stage-velocity-codex.sh`) and the user's own sign-in.

Integration example: [`examples/forge-consumer`](../examples/forge-consumer), a complete consumer of
admission, the sandbox, verification and publication that needs no provider account.

## Context-first policy: inherit it

Forge uses the same policy by default; do not write a second one. See [context.md](context.md).

```rust
autorouter_core::context::{POLICY, VERSION, section, current, upsert, remove};  // provider-independent
autorouter_runtime::context::{enabled, depth, launch_override};                  // delivery
```

`fusion::orchestrate` already adds the policy to provider prompts and records each task's version and
depth. A Forge provider with its own system prompt must send `POLICY` once per conversation, first,
and nothing else. Project memory stays in the operator's vault behind a per-workspace grant.

Use `autorouter_core::validity` for any saved knowledge: `parse` a note's frontmatter, judge search
rows with `judge` and take `select` for a prompt. Do not bind knowledge to one commit, and do not
show a state other than `verified` as current fact. The record format is in [context.md](context.md).

For a conversation Forge does not assemble itself, use `autorouter_runtime::recall::turn` and keep
the notes it hands back with the conversation. Velocity and Project Context are frozen after this
build.

## Code Mode is not part of the shared Rust engine

Upstream Codex Code Mode belongs to the pinned Codex package. It is not in `autorouter-core`,
`autorouter-providers` or `autorouter-runtime`, and Forge cannot inherit it by depending on them.
Forge has two options:

- integrate an officially supported Claude Code Mode interface, if one covers its needs; or
- build its own sandboxed programmable execution layer on top of the workbench and verifier.

Do not extract or reproduce proprietary internal components through unsupported mechanisms.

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

## Reuse now: the `autorouter-runtime` library (`runtime/src/lib.rs`)

The executable is one consumer of this library. [`examples/forge-consumer`](../examples/forge-consumer)
is a second: a separate workspace that depends on the library by path, creates a repository, runs one
agentic task against the offline fixture provider through admission, the sandbox and publication, and
checks the published branch and the untouched working tree (`cargo run --release` there).

| Need | Interface |
| --- | --- |
| Admission | `fusion::admit::command(&argv, &Environment { codex })` returns `Outcome::Done(exit)` or `Outcome::Fallback(reason)` before anything is written |
| Agent execution | `fusion::orchestrate(Orchestration { root, directory, task, statuses, specs, knowledge, harness, quiet, split, plan_only })` |
| Provider threads, cancellation | `fusion::provider::{Worker, Signals, Message}` |
| Tool brokerage | `fusion::workbench::{Workbench, Options, specs}` |
| Sandbox, staging, publication | `fusion::git::{Project, Staging, verify, verification_argv, publish_all}` |
| Toolchain mounts | `fusion::toolchain::{discover, resolve}` |
| Task replies, task graphs | `fusion::protocol` |
| Scheduling | `scheduler::{Queue, Job, Status}` |
| Demand assessment, receipts | `routing`, `registry` |
| Sessions and resume | task sessions are the `Store` below; interactive engine sessions belong to Codex |
| Context | `fusion::protocol` handoff bounds; `memory::Memory` for project notes |
| MCP, both directions | `autorouter_core::mcp::Server`, `fusion::run::mcp::serve`, `memory-mcp` |
| Engine IPC | `rpc::Rpc` |
| Code Mode | not a Rust component: it belongs to the pinned Codex package |

### Task state, sessions, accounting and compatibility

`autorouter_core::task` is the durable schema. A workspace keeps one SQLite file,
`<state>/workspaces/<id>/fusion/tasks.sqlite`, plus one private directory per task for artifacts,
logs, control files and the publication journal.

| Concern | Interface |
| --- | --- |
| Tasks and events | `Store::{open, get, save, recent, events}`; `Task { id, status, nodes, attempts, rest }` |
| Resource accounting | `Task::accounted_tokens`, `Task::report`; each attempt carries `usage` and `context` |
| Handoff to a session | `Store::{ensure_assignments, assign, claim, claimed, release, assignments, finding}` |
| Cancellation | `fusion::provider::Signals` in process; `control-<node>.json` in the task directory from outside |
| Verification | `fusion::git::verify` (Bubblewrap); receipts are stored on the task with their revision |
| Context management | `fusion::protocol` bounds handoffs and states every truncation; full text is kept as a hashed artifact |

Compatibility rules: unknown task keys are carried through `Task::rest` unchanged; state written by
the Python implementation loads in Rust and the reverse; database changes are additive
(`CREATE TABLE IF NOT EXISTS`); a published branch is only ever extended.

### Protocols for other processes

- `autorouter fusion-mcp`: MCP over stdio. A session sees only subtasks assigned to it, mutates them
  only with a claim token (stored hashed), and cannot verify its own work.
- `autorouter fusion-service`: newline-delimited JSON requests and events, used by the terminal
  frontend in `tui/`.
- `autorouter handoff anthropic TASK --node NODE --reassign`: the operator returns an abandoned
  claim to the queue. Claims do not expire.
- `autorouter handoff anthropic TASK`: a packet of objective, paths, results and verification
  receipts for a manual transfer, and `--result` to import the reviewed reply. It carries no
  conversation history.

### The workbench

```rust
let mut bench = Workbench::new(vec![("main".into(), Project::new(&root, &base)?)],
    &task_directory, &state_root, Options { writable, rules, toolchains, origins, persist: true })?;
let catalogue = workbench::specs();                     // give to the provider's `tools`
let (ok, text) = bench.call(name, &args, exhausted, pressure)?;  // errors are model-visible text
let ran = bench.run(&argv, seconds, &log, "main", true)?;        // sandboxed check, receipt + output
```

One thread owns the workbench. Providers run elsewhere and send `Message::Tool(params, reply)` to
it (`fusion/provider.rs`), so budget checks and overlay persistence need no locks. The overlay is on
disk before the model hears that an edit happened.

### The queue

```rust
let queue = Queue::open(&state)?;
let job = queue.add(prompt, directory, auto_resume, attempts, timeout_seconds)?;
queue.change("pause", id)?;              // cancel, pause, resume; cancel of a running job leaves a marker
let _lock = queue.worker_lock()?;        // one pass at a time; None if another holds it
queue.set(&mut job, Status::Completed, "done")?;
```

Running a job stays with the caller, because it depends on what "run" means. `runtime/src/jobs.rs`
is the Codex one, including the allowance gate.

Out of process: `autorouter memory-mcp` (MCP over stdio), `autorouter route-phase`, `autorouter job`,
`autorouter-runtime provider` and `autorouter-runtime fusion-tools`.

## What still depends on a vendor

| Component | Dependency |
| --- | --- |
| `fusion::provider` | builds `OpenAi`, `Anthropic`, `Local` or the fixture from a JSON spec; a new backend is a new arm |
| `fusion::admit` | discovers Codex, a logged-in `claude` and a local endpoint; reads AutoRouter's own configuration paths |
| `fusion::git::verification_argv` | Linux Bubblewrap |
| `routing` | reads OpenAI model ID suffixes |
| `rpc` | `initialize` payload and messages are Codex's |
| Relay, daemon (`relay.rs`, `main.rs`, in the executable) | Codex protocol throughout |

The library's errors are not uniform (`fusion::Fail`, `rpc::Result`, `autorouter_core::Result`), and
its names still say Fusion and AutoRouter. Neither blocks reuse; change them when Forge shows what it
needs.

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

- Claude participates only through a session you start yourself; nothing here runs Anthropic
  inference automatically unless the paid API provider is explicitly enabled.
- A claim has no expiry, and `request_handoff` on a Claude role leaves it waiting until the operator
  reassigns it.
- A live turn can be paused, cancelled or (Codex only) redirected; an assignment waiting on a session
  has nothing running to cancel.

See [velocity.md](velocity.md). Benchmark evidence is in `benchmarks/perf/`; no result there yet shows
that routing improves correctness or saves tokens.
