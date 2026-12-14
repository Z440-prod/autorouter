//! The reusable engine behind AutoRouter Velocity: native admission, the orchestrator, the
//! mediated workbench and sandbox, model routing and the client protocol. The `autorouter-runtime`
//! executable is one consumer; `examples/forge-consumer` is another.
//!
//! State, memory, graph and MCP services are in `autorouter-core`; provider adapters are in
//! `autorouter-providers`.

pub mod context;
pub mod fusion;
pub mod recall;
pub mod registry;
pub mod routing;
pub mod rpc;
pub mod scheduler;
