# Repository Guidelines

## Project Structure & Module Organization

Daily is a native GPUI desktop app with a Rust sidecar.

- `crates/daily-desktop-gpui/` owns native windows (`app/{mod,session,terminal,plugins,chrome}.rs`), views, `plugin_registry.rs`, project terminals, preferences, and the JSONL client. It has a separate Cargo workspace and lockfile.
- `crates/daily-app-protocol/` defines bounded shared JSONL frames, event/error constants (`events.rs`), and shared `boards`/`project`/`terminal` wire DTOs. `crates/daily-app-server/` implements the bounded-concurrency stdio sidecar.
- `packages/native-plugin-sdk/` documents the WIT interface for installable WebAssembly extensions.
- `packages/plugin-sdk/` is the compatibility TypeScript SDK used by external plugin repositories. Regenerate `packages/plugin-sdk/src/methods.generated.ts` from Rust with `npm run gen:protocol`.
- `crates/daily-agent-core/` is the standalone host-agnostic multi-agent SDK: model contract, model/tool loop, tools, transcript, compaction, supervision, workflows, recursive delegation, shared budgets and versioned checkpoints. It must not depend on HTTP, providers, desktop state, plugins or a database.
- `crates/daily-agent-providers/` owns native model protocols and HTTP transports. `ProviderModel` implements the core model contract. The unofficial Codex CLI login adapter requires the optional `login` feature.
- `crates/daily-desktop-runtime/` is the desktop backend: `runtime/` (`DailyRuntime` and thin command handlers), `state/` (workspace and sessions), `agent/` (`runner.rs`, events, turns/hooks and workspace tools), `plugins/` (manifests, Wasm `native.rs`, host RPC, plugin sessions and pending runs), `workers/` (`.daily/workers.sqlite3`), `capabilities.rs` (`.daily/capabilities.sqlite3`), `model/` (desktop model config/views), `settings/` (unified settings + image config, on-demand scopes, redacted views), `net/` (desktop HTTP + SSRF), `fs_utils/`, `db.rs`, and `tasks.rs` (`.daily/tasks.sqlite3`). It explicitly enables provider login support.
- `docs/` has the architecture, protocol, settings, plugin development, and subscription adapter docs. `examples/` has a minimal plugin.
- `build/`, `scripts/`, and the `build` section of `package.json` contain packaging assets and configuration. `out/`, `target/`, and `release/` are generated.

## Build, Test, and Development Commands

- `npm run dev` builds and runs GPUI and the sidecar from source. Append `-- /absolute/workspace` to open a specific folder.
- `npm run build` builds both native binaries without launching.
- `npm ci && npm test` installs the TypeScript checker and runs the Rust, GPUI and plugin contract checks.
- `npm run test:rust` runs the backend workspace tests with native extensions enabled.
- `npm run test:gpui` runs the native client tests, including the macOS glyph regression.
- `npm run check:protocol` checks the generated plugin SDK method list.
- `npm run check:arch` verifies crate dependency boundaries, foundation-layer acyclicity, GPUI theme hygiene, and command/WIT/SDK parity.
- `npm run check:agent-sdk` validates SDK isolation with a separate Cargo consumer.
- `npm run package:agent-sdk` validates and packages the two standalone SDK crates as a source archive.
- `npm run package:win` builds the Windows x64 sidecar, GPUI executable and unsigned NSIS installer.
- `npm run package:mac` builds the Apple Silicon GPUI app and produces a ZIP and DMG.

## Coding Style & Naming Conventions

Use strict TypeScript with two-space indentation for the compatibility SDK. Rust follows `rustfmt` defaults. Add a desktop command in `desktop_commands!` (`runtime/mod.rs`) and keep the handler thin. New plugin RPC methods go in `PLUGIN_RPC_METHODS` and the dispatcher. Regenerate the SDK method list and update the typed API when exposing a method there. Put generic agent execution in `daily-agent-core`, model protocols in `daily-agent-providers`, and desktop validation, persistence and plugin behavior in `daily-desktop-runtime`.

## Testing Guidelines

Add focused Rust tests beside the changed module. Sidecar integration tests exercise the actual JSONL process in `crates/daily-app-server/tests/`. Validate the GPUI build separately with its pinned toolchain and enable `runtime-shaders` for local macOS builds. Run strict Clippy for affected Rust workspaces. Test security fixes at the lowest boundary enforcing the invariant.

## Commit & Pull Request Guidelines

Prefer concise imperative commits with `feat:`, `fix:`, `refactor:`, `docs:`, or `chore:` when useful. Pull requests should state behavior changes, validation commands, linked issues, and UI screenshots or recordings where applicable.

## Security & Configuration Tips

Keep native WebAssembly component execution bounded and route its capabilities through the Rust host. GPUI renders declared views and uses the sidecar for plugin operations. The Rust host validates every RPC. Preserve path canonicalization/symlink checks, size and collection limits, atomic persistence, SSRF/DNS-rebinding defenses, bounded protocol frames, the user/local-only rule for provider configurations, and the absolute-path and localhost-only rules for development plugins.

Do not commit `.daily/`, `*.local`, API keys, `out/`, `target/`, or `release/`. Provider keys belong in user or local settings or environment variables (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`); `CODEX_CA_CERTIFICATE` and `SSL_CERT_FILE` add CAs for model requests.
