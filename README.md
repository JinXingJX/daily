# Daily

[![CI](https://github.com/JinXingJX/daily/actions/workflows/ci.yml/badge.svg)](https://github.com/JinXingJX/daily/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[简体中文](README.zh-CN.md)

Daily is a local desktop workbench for running AI agents against a folder on your machine. It pairs a native GPUI interface with a Rust runtime that owns the agent loop, model providers, persistence, and a validated plugin host API.

<!-- Screenshot: add docs/images/workbench.png and reference it here. -->

## Features

- **Persistent tasks.** Each workspace keeps its chat sessions, turns, tool calls, and memory under `<workspace>/.daily/`. Several sessions can run at the same time.
- **Inspectable runs.** Every model request, tool call, and result is recorded as a step you can expand, with the tokens each turn used. Failed or stopped turns continue from their last checkpoint.
- **Bring your own model.** OpenAI-compatible APIs (OpenAI, local servers, gateways), Anthropic, and Gemini with an API key, all with native tool calling and streaming. Optional, unofficial adapters reuse a local Codex CLI or Antigravity sign-in.
- **Agents and hooks.** Configure agents with their own model, prompt, context folders, and plugins. Route a message with `@Agent Name`, and run other agents automatically before or after a turn.
- **Workspace tools.** Agents can list, read, and search files in the workspace (read-only; the private `.daily` folder is hidden). Several reads of one step run in parallel.
- **Standalone multi-agent SDK.** [`daily-agent-core`](crates/daily-agent-core) provides supervision, serial/parallel/DAG workflows, recursive agents, shared budgets and versioned checkpoints; [`daily-agent-providers`](crates/daily-agent-providers) supplies model protocols. Run `cargo run -p daily-agent-core --example framework` offline. The desktop retains the `daily_core::sdk` compatibility entry point.
- **Plugins.** Writer, Trading Timeline, Journal, and Short Drama are built in. Installable WebAssembly extensions use the validated host API.
- **Project terminals.** Run Codex CLI and Claude Code in project directories and view session history and quota when available.

## Status

GPUI is in preview. Local verification uses Apple Silicon macOS, and CI builds Windows x64. First-party background workflows and Short Drama video tools are still being ported.

## Quick start

- On Apple Silicon macOS 14 or later, install the Xcode Command Line Tools. On Windows 10/11 x64, install Visual Studio Build Tools with the C++ desktop workload and a Windows SDK.
- Install [rustup](https://rustup.rs) and Node.js 22.12 or later. The build scripts use Rust 1.98.1.

```bash
git clone https://github.com/JinXingJX/daily.git
cd daily
rustup toolchain install 1.98.1 --profile minimal
npm run dev
```

This checks and incrementally rebuilds the native desktop app and its Rust sidecar before launching. The first build downloads Rust dependencies. Running from source requires neither `npm ci` nor a DMG installation.

Pass an explicit folder to open a workspace directly. Without a path, Daily restores the last windows or opens the workspace picker.

```bash
npm run dev -- "/path/to/workspace"
```

See the [Windows guide](docs/windows.md) for source builds and packaging on Windows.

## Configure a model

Open **Settings** and choose the user or local scope in the JSON editor.

### API key providers

Configure the provider, model ID, and credentials in `auth.configs`. Set `apiKeyEnv` to reference an environment variable.

| Provider | Default base URL | Environment variables |
| --- | --- | --- |
| OpenAI compatible | `https://api.openai.com/v1` | `OPENAI_API_KEY` |
| Anthropic | `https://api.anthropic.com/v1` | `ANTHROPIC_API_KEY` |
| Gemini | `https://generativelanguage.googleapis.com/v1beta` | `GEMINI_API_KEY`, `GOOGLE_API_KEY` |

Change the base URL to use a compatible server such as Ollama (`http://localhost:11434/v1`) or a gateway. Keys entered in the UI are saved to `~/.daily/settings.json`, outside your workspaces. See [docs/settings.md](docs/settings.md) for the file format.

### Codex and Antigravity (unofficial)

Daily can also reuse the sign-in of a locally installed Codex CLI or Antigravity 2.x client. **These adapters are unofficial, not affiliated with OpenAI or Google, may violate those services' terms, and can stop working at any time.** Read [docs/subscription-adapters.md](docs/subscription-adapters.md) before enabling them; the Antigravity adapter also needs an OAuth client secret that Daily does not ship.

## Workspaces and data

| Path | Contents |
| --- | --- |
| `<workspace>/.daily/workspace.json` | Task tree and agents |
| `<workspace>/.daily/sessions/` | One file per chat session |
| `<workspace>/.daily/plugins.json` | Installed and enabled plugins |
| `<workspace>/.daily/settings.json` | Project settings (shareable) |
| `<workspace>/.daily/settings.local.json` | Local settings (do not commit) |
| `~/.daily/settings.json` | User settings, including provider keys |

Add `.daily/` to the workspace's `.gitignore` unless you intend to share it. Settings use **local > project > user** precedence; provider endpoints and keys are only read from user and local settings, so a shared repository cannot redirect your credentials.

## Plugins

Open Writer, Trading Timeline, Journal, and Short Drama from **Plugins** in the sidebar. Native workbenches use the original plugin IDs to read existing workspace data.

To install a native extension, select a `plugin.json` with a `.wasm` entry. See the [native SDK](packages/native-plugin-sdk) and [example component](examples/native-plugin). The TypeScript SDK remains available to existing plugin projects.

## Architecture

```text
GPUI client ──JSONL over stdio──▶ daily-app-server
                                 └── daily-desktop-runtime: plugins, settings, sessions, persistence
                                     ├── daily-agent-core: agent SDK
                                     └── daily-agent-providers: model transport
```

Each workspace window owns a sidecar process. See [architecture](docs/architecture.md) and [protocol](docs/protocol.md).

## Development

| Command | What it does |
| --- | --- |
| `npm run dev` | Build and launch the debug GPUI client and sidecar |
| `npm run build` | Build the debug GPUI client and sidecar |
| `npm ci && npm test` | Install SDK verification dependencies, then run Rust tests and plugin protocol checks |
| `npm run gen:protocol` | Generate the plugin SDK's RPC method list from Rust |
| `npm run check:arch` | Verify crate boundaries, layer acyclicity, GPUI hygiene, and protocol/WIT/SDK parity |
| `npm run package:agent-sdk` | Validate and package the standalone Rust SDK source |
| `npm run package:win` | Build the Windows x64 NSIS installer in `release/gpui/` |
| `npm run package:mac` | Build the macOS arm64 ZIP and DMG in `release/gpui/` |

Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request.

## Known limitations

- Builds are unsigned. Windows CI validates native builds and sidecar behavior; interactive desktop behavior still needs a Windows smoke test.
- Antigravity sign-in depends on macOS Keychain and is unavailable on Windows; API-key providers work across platforms.
- Agent system prompts and built-in model prompts are English.
- The plugin marketplace is a static demo list.
- Up to 4 sessions per workspace run at once.
- Token budgets for history and tool results are estimated, not counted with each provider's tokenizer.

## Disclaimer

Daily is provided as is, under the MIT license. You are responsible for how you use connected model providers and for complying with their terms. The Codex and Antigravity adapters are unofficial and unsupported by their vendors.

## License

[MIT](LICENSE) © 2026 JinXingJX
