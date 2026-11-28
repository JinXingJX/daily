//! The Daily desktop backend, built on `daily-agent-core` and `daily-agent-providers`.
//!
//! Two entry points:
//!
//! - [`DailyRuntime`] is the whole desktop backend for one workspace: sessions, settings,
//!   plugins and the command table the app server exposes.
//! - [`sdk`] is the compatibility facade for existing desktop-configured agent tasks.
//!   New embedders should use `daily-agent-core` directly; its `multi_agent` example runs
//!   without HTTP, credentials, plugins, or a desktop workspace.

mod agent;
mod agent_checkpoints;
mod boards;
mod capabilities;
mod db;
mod error;
mod fs_utils;
mod harness;
mod limits;
mod mcp;
mod model;
mod net;
mod plugins;
mod project_inspect;
mod prompts;
mod runtime;
mod settings;
mod skills;
mod state;
mod tasks;
mod terminal;
mod terminal_sessions;
mod terminal_worker;
mod util;
mod workers;
mod workspace_lock;
mod worktrees;

#[cfg(all(test, feature = "ts"))]
mod protocol_exports;

pub use agent::sdk;
pub use error::{CoreError, CoreResult};
pub use mcp::run_mcp_stdio_bridge;
pub use runtime::{DailyRuntime, DESKTOP_COMMANDS};
pub use terminal_sessions::write_claude_statusline;
pub use terminal_worker::TerminalWorker;
pub use workspace_lock::WorkspaceWriteLock;
