# Durable plugin tasks

Task execution belongs to a workspace, not to a page. The Rust sidecar owns dedicated SQLite databases per domain: `.daily/tasks.sqlite3` (durable tasks, events, operations), `.daily/workers.sqlite3` (worker threads, outbox, questions, router inbox), and `.daily/capabilities.sqlite3` (plugin tool calls and object focus). Existing workspaces with legacy monolithic `.daily/tasks.sqlite3` migrate automatically and idempotently on startup. The native extension dispatcher claims declared task kinds in the sidecar independently of GPUI views.

## Contract

- `tasks.submit({kind, scope, requestKey, input, exclusiveKey?})` commits a queued
  task before acknowledging it. Reusing a request key with identical parameters
  returns the same task; conflicting parameters are rejected.
- `tasks.get({taskId})` and `tasks.list({scope?, kind?})` return authoritative
  snapshots. `tasks.events({after, limit?})` returns ordered, durable changes and
  a cursor. Consumers replay from the last cursor; live notifications are hints.
- Activated plugins claim registered kinds using `tasks.claim({kinds})`. A claim
  has a fresh attempt id and lease token. Only that claim may heartbeat, publish
  progress/checkpoints, or finish the attempt.
- `tasks.update` saves progress and checkpoints. `tasks.finish` atomically saves
  the result and changes status to `completed`, `waiting_input`, or `failed`.
- `tasks.cancel` requests cancellation; removing a view never cancels a task.
  `tasks.retry` explicitly queues a failed/interrupted/cancelled task; `tasks.resume`
  queues a task waiting for input. Checkpoints survive both operations.
  By default, failed/interrupted image requests retain their recorded error.
  After the user verifies the previous outcome and accepts a possible additional
  charge, `host.tasks.retry(taskId, { retryImageRequests: true })` authorizes one
  new attempt for those image requests. Completed and still-running operations
  are retained; a later failure needs fresh authorization.
- `tasks.call` journals a model/image/agent operation under `(taskId, operationKey)`
  before running it in the sidecar. Reattaching to the same operation returns its
  recorded result. An operation interrupted by a sidecar restart is never blindly
  replayed: its external outcome may be unknown.

Only enabled plugins can access their own tasks. Worker mutations require a
valid plugin identity and an unexpired lease. Input, checkpoints and operation results
are bounded. Snapshots and their event cursor are committed in the same database
transaction. An expired lease or runtime restart marks a running attempt
`interrupted`; it does not pretend that an external side effect was rolled back.

## Lifecycle

The native extension runner lives in the sidecar. Closing a workspace window releases its subscriptions while the application holds the workspace process. Application shutdown ends execution and preserves task data. After an interruption, a user can continue the attempt from its saved checkpoint. Journaled operations keep their results so a completed external call can be reused.

Task snapshots are separate from view preferences (draft text, selected tab,
scroll position). Keeping a view alive is optional and never required for task
correctness. Plugin handlers must persist domain results before completing and
make finalization idempotent, since interruption may occur between domain writes
and the task completion transaction.

## Agent SDK checkpoints

The generic multi-agent engine has a separate `CheckpointStore` contract. Daily implements it in `crates/daily-desktop-runtime/src/agent_checkpoints.rs`, backed by `.daily/agent-runs.sqlite3`. It stores versioned agent and workflow snapshots with revision fencing. Chat and plugin checkpoints reference a run ID; credentials and tool closures are rebound by the host. Completed tool calls and child results are retained; interrupted external tools require explicit resolution. This store does not replace the task queue, its leases, operation journal or durable event cursor. See the [SDK recovery contract](../crates/daily-agent-core/README.md#durable-execution-and-explicit-recovery).

## Verification

Run the backend and native extension tests from the repository root.

```sh
npm run test:rust
npm run test:gpui
```

The runtime suite exercises restart recovery, lease expiry, operation replay, and native components completing tasks independently of a view.

### Live ACP

Build the sidecar with `npm run backend:build`. Run
`node scripts/test-acp-live.mjs --live` with the Claude and Codex ACP adapters
and an ACP-capable `agy` on PATH. Existing CLI sign-ins are used. Set
`DAILY_QA_CLAUDE`, `DAILY_QA_CODEX` and `DAILY_QA_AGY` to test specific
executable paths.

The fixture uses a temporary Daily workspace and a synthetic plugin. It
checks Claude → Codex → Antigravity → Claude in three Router/Worker pairs.
Each pair must stream model output, use MCP to delegate and load a Skill,
save one artifact with approval, and continue the same Worker session.
`--pair=claude-acp` selects one Router and `--restart-at-approval` verifies
the persisted approval against a fresh sidecar.
