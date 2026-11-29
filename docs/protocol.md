# Sidecar protocol (v3)

GPUI talks to `daily-app-server` over the child process's stdin and stdout. Each frame is one line of UTF-8 JSON, at most 32 MiB in either direction. Logs go to stderr.

The sidecar is started as:

```bash
daily-app-server --project-root /absolute/path/to/workspace
```

## Frames from the sidecar

### `ready`

Sent once after the workspace loads. GPUI rejects the sidecar if the version or root differs from what it expects.

```json
{ "kind": "ready", "protocolVersion": 3, "workspaceRoot": "/Users/me/project" }
```

### `response`

Answers one request, matched by `id`.

```json
{ "kind": "response", "id": "7", "ok": true, "result": { } }
{ "kind": "response", "id": "8", "ok": false, "error": { "code": "invalid_params", "message": "…" } }
```

### `event`

Pushed at any time.

| `event` | Payload |
| --- | --- |
| `workspace://state` | Scoped workspace snapshot (`Snapshot`) pushed to workspace observers |
| `session://state` | Scoped session delta/invalidation (`SessionUpdate`) pushed to session observers |
| `boards://changed` | `{ "boardId", "revision" }` or `{ "boardId", "deleted": true }` on spatial board updates |
| `terminal://output` | `{ "id", "dataBase64", "startOffset" }` streamed to terminal observers |
| `terminal://changed` | `{ "id" }` when terminal sessions open, exit, or close |
| `terminal://exit` | `{ "id", "exitCode" }` when a terminal PTY exits |
| `capabilities://changed` | Capability run/approval update notification |
| `harness://interaction` | Harness permission/interaction update notification |
| `harness://run` | Harness run progress notification |
| `app://state` | Legacy unscoped `{ "kind": "snapshot", "snapshot": AppSnapshot }` or `{ "kind": "turn_delta", "delta": TurnDelta }` |
| `plugin://agent-progress` | Event view patches for a plugin task, tagged with the plugin, view, and `streamId` |

### `fatal`

The sidecar cannot continue (for example the workspace failed to load). GPUI displays the error.

```json
{ "kind": "fatal", "error": { "code": "startup_failed", "message": "…" } }
```

## Frames to the sidecar

```json
{ "kind": "request", "protocolVersion": 3, "id": "7", "method": "open_session", "params": { "input": { "sessionId": 3 } } }
```

`params.input` holds the command input. Requests are handled concurrently.

## Commands

See `desktop_commands!` in `crates/daily-desktop-runtime/src/runtime/mod.rs` for the command list.

| Group | Commands |
| --- | --- |
| State and settings | `get_workspace_snapshot`, `get_session_snapshot`, `get_settings_scopes`, `observe_state`, `unobserve_state`, `reload_settings`, `save_settings_file_content`, `save_auth_settings_content`, `delete_auth_settings_content` |
| Codex & harnesses | `get_codex_auth_status`, `start_codex_login`, `save_codex_auth_settings_content`, `save_harness_config`, `delete_harness_config`, `check_harnesses_availability`, `set_default_harness`, `set_session_runtime`, `probe_harness`, `harness_respond_interaction`, `list_projected_skills` |
| Workspace & projects | `create_workspace_node`, `add_project`, `remove_project`, `create_worktree_session`, `rename_workspace_node`, `move_workspace_node`, `delete_workspace_node`, `open_session`, `project_list_files`, `project_read_file`, `project_git_changes` |
| Spatial boards | `board_list`, `board_get`, `board_save`, `board_propose`, `board_delete` |
| Terminals | `terminal_list`, `terminal_create`, `terminal_write`, `terminal_resize`, `terminal_close`, `terminal_history`, `terminal_observe`, `terminal_unobserve`, `terminal_saved_sessions`, `terminal_claude_quota` |
| Agents | `create_agent_app`, `update_agent_app`, `delete_agent_app`, `bind_session_agent`, `list_context_roots` |
| Plugins & tasks | `list_plugins`, `install_plugin`, `install_local_dev_plugin`, `uninstall_plugin`, `enable_plugin`, `disable_plugin`, `save_plugin_settings`, `reload_plugins`, `native_plugin_install`, `native_plugin_dispatch`, `plugin_host_rpc`, `list_workspace_tasks`, `workspace_task`, `get_task_runtime_status` |
| Turns | `run_session_turn`, `resume_run`, `retry_session_turn`, `continue_session_turn`, `stop_session_turn` |

A stdio client opts into scoped delivery with `observe_state`. The request
contains a unique numeric `input.id` and an optional `input.sessionId`. The
response includes the initial snapshot. Omitting the session ID returns the
workspace projection without a transcript. A session snapshot carries that
conversation and its pending harness interactions. `unobserve_state` releases
the ID. A connection stays in scoped mode after releasing its last observation.

Workspace observations receive `workspace://state` snapshots. Session
observations receive `session://state` patches and invalidations for the
selected ID. Turn deltas include `revision` and `previousSessionRevision`.
An older or duplicate delta can be discarded. A delta whose predecessor is
newer than the installed conversation projection requires
`get_session_snapshot`. Revisions allocated to other conversations can be
skipped. `get_workspace_snapshot` refreshes the workspace projection. Legacy
stdio callers that never observe state still receive `app://state`.

The terminal worker (`daily-app-server --terminal-worker`) exclusively owns the terminal commands (`terminal_*`) over its own stdio connection. `terminal_observe` registers `input.id` for `input.terminalId` and returns bounded history with byte offsets. `terminal_unobserve` releases the observation. History and live bytes can overlap at attachment. Clients deduplicate by offset and request `terminal_history` after a gap.

`plugin_host_rpc` carries a plugin call: `{ "pluginId", "method", "payload" }`. Methods are listed in `PLUGIN_RPC_METHODS` (`crates/daily-desktop-runtime/src/plugins/rpc/mod.rs`, generated into `packages/plugin-sdk/src/methods.generated.ts`).

## Error codes

| Code | Meaning |
| --- | --- |
| `unknown_command` | The method is not a desktop command |
| `invalid_params` | The input did not match the command's schema |
| `not_found` | A referenced session, agent, plugin, view, or RPC method does not exist |
| `plugin_disabled` | The plugin is installed but disabled |
| `payload_too_large` | A request or plugin payload exceeds its limit |
| `unavailable` | Runtime state is temporarily unavailable |
| `command_failed` | Any other failure; the message explains it |
| `invalid_request` | The frame could not be decoded as a request |
| `unsupported_protocol` | The request used a different protocol version or frame kind |
| `response_too_large` | The result would exceed the frame limit |
| `server_busy` | The sidecar reached its concurrent request cap (64 in-flight requests) |
| `startup_failed` | Sent in a `fatal` frame when the sidecar cannot start |

## Timeouts

The GPUI client allows 20 seconds for the startup handshake and 30 seconds per request. Background tasks expose their progress through snapshots and events. If the process exits, pending requests fail.
