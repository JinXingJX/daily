# Architecture

GPUI owns a registry of workspace processes. Windows on the same canonical
workspace attach to the same Rust sidecar and select their own conversations.
The workspace sidecar owns agent requests, plugins, task scheduling, settings,
and persistence. A separate process owns the workspace's PTYs.

```text
GPUI windows ──▶ workspace registry
                   ├── JSONL ──▶ daily-app-server (workspace)
                   │               └── daily-desktop-runtime
                   │                   ├── daily-agent-core
                   │                   └── daily-agent-providers
                   └── JSONL ──▶ daily-app-server --terminal-worker
```

## Repository map

| Path | Responsibility |
| --- | --- |
| `crates/daily-desktop-gpui/` | Native windows (`app/{mod,session,terminal,plugins,chrome}.rs`), spatial canvas, project terminals, settings, built-in workbenches, `plugin_registry.rs`, `theme.rs`/`ui.rs` and sidecar client |
| `crates/daily-app-protocol/` | Shared JSONL frames, protocol version, frame reader, canonical event/error constants (`events.rs`), and shared `boards`, `project`, and `terminal` wire DTOs |
| `packages/native-plugin-sdk/` | WIT contract for native extension components |
| `packages/plugin-sdk/` | Compatibility SDK for external TypeScript plugin projects and the generated RPC method list |
| `crates/daily-app-server/` | Bounded-concurrency stdio protocol server |
| `crates/daily-desktop-runtime/src/tasks.rs` | Durable SQLite task queue (`.daily/tasks.sqlite3`), leases, checkpoints, ordered events and operation results (bootstrapped via canonical `db.rs`) |
| `crates/daily-agent-core/` | Standalone host-agnostic SDK: model interface, loop, async tools, transcripts, compaction, events, budgets, sub-agents and pause/resume state; no HTTP, provider, or desktop dependency |
| `crates/daily-agent-providers/` | Native model adapters and HTTP transports; `ProviderModel` binds them to the core contract; Codex CLI login requires the optional `login` feature |
| `crates/daily-desktop-runtime/` | Desktop `runtime/`, `state/`, `agent/` (`runner.rs`, turns/planning/composition/hooks/workspace tools), `plugins/` (manifests, built-in native `workbenches/`, Wasm `native.rs`, host RPC), `workers/` (`.daily/workers.sqlite3`), `capabilities.rs` (`.daily/capabilities.sqlite3`), `mcp/`, `harness/`, `boards.rs`, `settings/`, `db.rs`, `net/` (HTTP + SSRF), and `fs_utils/` |

## Process model

The registry starts `daily-app-server --project-root <canonical path>` once per
workspace. A separate workspace lock excludes a second writer. Closing a window
releases its subscriptions and leaves both processes available while the
application runs. On application quit, GPUI asks the processes to shut down.
A failed workspace sidecar can be restarted while the terminal worker and its
PTYs remain alive. Reopening a terminal loads its bounded scrollback and
continues receiving bytes by offset.

GPUI saves window bounds and workspace paths to `gpui-window-state.json`. The first launch can import the existing window and preference files. Session, plugin and settings data continue to live in the workspace's `.daily/` directory.

The task inbox reads durable snapshots from `.daily/tasks.sqlite3`, worker state and router inbox live in `.daily/workers.sqlite3`, and plugin tool calls/focus live in `.daily/capabilities.sqlite3` (existing workspaces with legacy monolithic `.daily/tasks.sqlite3` migrate automatically on startup). An interrupted attempt requires explicit continuation. External operations are journaled before dispatch and their results survive the loss of a worker. See [Durable plugin tasks](task-runtime.md).

## Projects and Git checkouts

A registered project uses its original directory by default. A Worktree session
creates a linked checkout and a dedicated branch under workspace management.
Additional sessions can bind to the same checkout without sharing their
transcripts. Agent working directories, file inspection, and Git diff use the
bound checkout. A Git subdirectory registered as a project retains its relative
location in the new worktree. Session and project removal leave Git worktree
files and branches available for explicit cleanup.

## Generated contracts

Rust is the source of truth for the wire format. `crates/daily-app-protocol/` holds shared frames, event/error constants, and `boards`/`project`/`terminal` wire types consumed directly by both the backend and GPUI. `desktop_commands!` declares the dispatcher and the public Rust command list. `npm run gen:protocol` parses `PLUGIN_RPC_METHODS` directly from Rust to regenerate the TypeScript SDK's RPC method list (`packages/plugin-sdk/src/methods.generated.ts`). Run `npm run check:protocol` to verify it, and `npm run check:arch` to verify crate boundaries, layer acyclicity, GPUI theme hygiene, domain SQLite isolation, and command/WIT/SDK parity.

## Agent runtime

`crates/daily-agent-core/` owns the model/tool loop: building requests, streaming, native tool-call transcripts, async tool execution, pauses/resumes, compaction, sub-agents and final output. Callers describe an `AgentTask` and supply an `Arc<dyn Model>`. The model contract carries no HTTP client, credentials, provider enum, desktop session or turn ids. See the [SDK README](../crates/daily-agent-core/README.md) and `cargo run -p daily-agent-core --example multi_agent` for a fully offline example.

`daily-agent-providers::ProviderModel` supplies built-in protocols through this interface. Resolved provider configuration is separate from desktop authentication settings and views. Default provider builds omit CLI/desktop login modules; Daily enables the `login` feature explicitly. Proxy, CA and network validation policies remain owned by the host.

`daily_desktop_runtime::agent::runner` binds desktop `ModelConfig` and `AgentTask` executions directly onto `daily_agent_core` and `daily_agent_providers::ProviderModel` with zero duplicate SDK facade. Settings, history selection, hook prompts, plugin identities and `.daily` persistence belong to `daily-desktop-runtime`.

The core supplies `RunSupervisor`, serial/parallel/DAG workflows, independently bound recursive agents and handoffs. Descendants share cancellation, model/tool concurrency, absolute deadlines and aggregate request/tool/token budgets. Hooks use owned futures and the same turn budget. Versioned checkpoints use compare-and-swap revisions; they preserve the pending model round, completed tool cursor and recursive frames. The desktop adapter stores them in `.daily/agent-runs.sqlite3`; session and plugin state carry a run reference instead of copying transcripts/images. Failed runs reload current credentials. Completed results are reused; uncertain tools require a result or an explicit safe replay decision. Workflow state is also durable, so a completed child is recovered even if the parent graph write was interrupted. SDK event replay is bounded and process-local; durable plugin task events use their separate queue database.

The SDK CI job tests default features on Linux, macOS and Windows. `npm run package:agent-sdk` validates a two-crate source archive; `npm run check:agent-sdk` also compiles and runs an external Cargo consumer, checks its resolved dependency graph, and ensures the desktop and login features are absent.

- **Transcript.** Each model response that calls tools is kept as a round: the model's text, its calls, any opaque reasoning the provider returned, and one result per call. Adapters send rounds back in the provider's own format (`tool` messages, `tool_use`/`tool_result` blocks, `functionCall`/`functionResponse` parts, Responses `function_call` items), reasoning included. The request prefix does not change between steps — the system prompt and tool list are fixed for a run and per-step notes are appended — so provider caches keep hitting.
- **Tools** are async: a call can await, has an optional timeout, and is cancelled when the run stops. Calls of one response to tools marked side-effect free run in parallel. A failed or unknown tool is answered with an error result the model can react to.
- **Budgets.** A run has a step limit and shares aggregate limits across descendants; on the last step tools stay declared but may not be called. Tool results beyond a token estimate are folded into a model-written summary, never splitting a round.
- **Errors and usage.** Model failures are typed (`ModelError`: auth, rate limit, overload, context overflow, …); transient ones are retried with backoff until output starts streaming. Every response reports token usage and why it stopped, so a cut-off answer is distinguishable from a finished one.

### Tools

- **Workspace tools** (`agent/workspace_tools.rs`): `workspace.list`, `workspace.read`, and `workspace.search` give chat agents read-only access to the workspace through the same sandbox as the plugin workspace API (no absolute paths, traversal, symlink escapes, or `.daily`). Output is size-bounded; they run on the blocking thread pool, in parallel, with a timeout.
- **Dynamic tools**: plugins define tools for a single run. A `sync` tool returns a fixed observation; an `async` tool pauses the run. The SDK persists the pending state and returns its `runId`; the caller resumes with the result and the SDK injects one tool observation before the next model request.
- **Agents as tools**: a task can offer agents the model calls like tools (`subagent.<id>`, input `{ task }`). With `allowCreate` the model may define up to 8 of its own through `agent.create`. Delegates may recurse within the shared depth limit, select a model binding and hand off execution. They receive only the allowed parent tool subset; an async tool pauses the complete delegation stack.

### Chat turns

- `run_session_turn` queues the turn and returns immediately; the turn runs on a background task and streams `turn_delta` events. Up to `MAX_CONCURRENT_TURNS` (4) sessions per workspace run at once; each session runs one turn at a time.
- Main chat runs the workspace Router. Its durable inbox serializes requests and Worker receipts for each conversation. It discovers plugin Workers and configured specialists through the worker directory.
- Before and after hooks run one bounded model round per configured hook, serially or in parallel. Their output is attached to the turn.
- Durable events persist the session atomically; stream chunks only update memory and the UI. On restart, turns that were running are marked failed and can continue from their checkpoint.
- Stopping a turn aborts its task at the next await point and records it as stopped; it can continue later.
- History: earlier messages are replayed newest first within a token budget; older ones are folded into a summary saved with the session. The running turn's own messages are not replayed.

## Plugins

Plugins are installed per workspace (`.daily/plugins.json`). GPUI provides native workbenches for Writer, Timeline, Journal and Short Drama; these share the original plugin IDs and storage while registering their full tools, embedded Skills, prompt templates, and durable AI task pipelines natively in `daily-desktop-runtime`. Installable extensions provide WebAssembly components with declared views, task kinds and agent tools.

- **Views** are rendered by GPUI from declarative components. The sidecar activates extensions and handles their background dispatch independently of views.
- **Host API**: every call is a plugin RPC dispatched by `plugins/rpc/mod.rs`. There is no per-capability permission system: an enabled plugin can call every method, so plugins are trusted code. The host still enforces enablement, path sandboxing, payload and collection limits, atomic writes, and the network guard.
- **Agent APIs**: `agent.task.*` provides structured tasks with system/user/final prompts, context blocks, dynamic tools, sub-agents, and limits. Tasks can be linked to a host-owned agent session (`agent.session.*`), which keeps conversation history, run records, and compaction summaries. Pending runs live in `.daily/plugin-agent-task-runs/`, bound to the plugin that created them.
- **Storage**: `storage.*` keeps small JSON values per plugin with atomic compare-and-swap; `plugin.files.*` is a private folder under `.daily/plugin-files/<plugin>/`; `workspace.*` reads and writes workspace files outside `.daily`.
- **Network**: `network.fetch` allows only public HTTP(S) targets, re-resolves DNS on every redirect, ignores system proxies, rejects credentials in URLs and unsafe headers, strips credentials on cross-origin redirects, and caps responses at 2 MiB.
- **Installation** validates the selected manifest, its relative Wasm entry and the component ABI before enabling the extension.

See the [native extension SDK](../packages/native-plugin-sdk) for the manifest and WIT contract.

### Router and plugin Workers

The Router dispatches plugin work through host tools. A plugin that declares tools or Skills gets a Worker with its own transcript and the plugin's capability set. A Worker can inherit the source conversation's Harness and model or use a per-plugin override. The runtime keys scoped conversations by plugin, exact object and source conversation, such as a journal entry, chapter or scene.

Daily Native binds plugin tools in-process. ACP renders the same capability set over Daily MCP for Claude Code, Codex and Antigravity. Each Worker can list and read its bound Skills, ask for clarification and await scoped approval. The host validates requests and queues tool invocations against the plugin's existing handlers. Pending Native calls resume from a Core checkpoint. Pending ACP calls release the external process and start a new turn segment using the stored result.

Worker tasks, tool calls and Router receipts are durable across `.daily/tasks.sqlite3`, `.daily/workers.sqlite3`, and `.daily/capabilities.sqlite3`. Worker and plugin tool leases have separate capacity limits. Domain results can reference a plugin view and object.

## Settings and providers

Settings merge user, project, and local scopes (local wins). Provider configurations (`auth.configs`: endpoint, key, Codex folder) are only read from user and local scopes. Each provider configuration resolves its own key from `apiKeyEnv`, `apiKey`, or the provider's conventional environment variable. See [settings.md](settings.md).

## Security boundaries

- WebAssembly components run with memory and fuel limits. Each imported host call is scoped to the installed plugin and validated in Rust.
- Workspace and plugin paths reject absolute paths, traversal, symlink escapes, and `.daily`.
- State and settings writes are atomic; files, frames, and collections have explicit size limits; malformed workspace files are rejected before use.

The trust model is in [../SECURITY.md](../SECURITY.md).
