//! The Daily desktop backend, built directly on `daily-agent-core` and `daily-agent-providers`.
//!
//! [`DailyRuntime`] owns one workspace's sessions, settings, plugins, and the command table
//! exposed by `daily-app-server`. External embedders should depend on `daily-agent-core` and
//! `daily-agent-providers` directly.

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

pub use error::{CoreError, CoreResult};
pub use mcp::run_mcp_stdio_bridge;
pub use runtime::{DailyRuntime, DESKTOP_COMMANDS};
pub use terminal_sessions::write_claude_statusline;
pub use terminal_worker::TerminalWorker;
pub use workspace_lock::WorkspaceWriteLock;
