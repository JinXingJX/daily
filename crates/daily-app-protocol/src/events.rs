//! Canonical sidecar event channel names and protocol error codes shared across
//! `daily-desktop-runtime`, `daily-app-server`, and `daily-desktop-gpui`.

pub const EVENT_WORKSPACE_STATE: &str = "workspace://state";
pub const EVENT_SESSION_STATE: &str = "session://state";
pub const EVENT_TERMINAL_OUTPUT: &str = "terminal://output";
pub const EVENT_TERMINAL_EXIT: &str = "terminal://exit";
pub const EVENT_TERMINAL_CHANGED: &str = "terminal://changed";
pub const EVENT_BOARDS_CHANGED: &str = "boards://changed";
pub const EVENT_CAPABILITIES_CHANGED: &str = "capabilities://changed";
pub const EVENT_HARNESS_INTERACTION: &str = "harness://interaction";
pub const EVENT_HARNESS_RUN: &str = "harness://run";

pub const ERR_FRAME_TOO_LARGE: &str = "frame_too_large";
pub const ERR_RESPONSE_TOO_LARGE: &str = "response_too_large";
pub const ERR_INVALID_REQUEST: &str = "invalid_request";
pub const ERR_UNSUPPORTED_PROTOCOL: &str = "unsupported_protocol";
pub const ERR_STARTUP_FAILED: &str = "startup_failed";
pub const ERR_SERVER_BUSY: &str = "server_busy";
