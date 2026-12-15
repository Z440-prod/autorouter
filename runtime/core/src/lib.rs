//! Provider-independent pieces of AutoRouter, shared with future consumers.
pub mod context;
pub mod graph;
pub mod mcp;
pub mod memory;
mod state;
pub mod task;
pub mod validity;
pub mod watch;

pub use state::State;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
