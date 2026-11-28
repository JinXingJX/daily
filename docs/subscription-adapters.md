# Agent Harnesses (Native + ACP) & Providers

Daily uses a unified **Agent Harness** architecture so every Agent can run either on Daily's built-in in-process runtime or through an external ACP (Agent Client Protocol) CLI, while sharing the exact same workspace plugins, approval gates, and UI cards.

## Agent Harnesses

Configure harnesses in **Settings → Harnesses & providers**:

| Harness | Kind | Default Command | Plugin Bridge |
| --- | --- | --- | --- |
| **Daily Native** | `daily_native` | Built-in (`daily-agent-core`) | Direct in-process plugin tools & workers |
| **Antigravity (ACP)** | `antigravity_acp` | `agy acp` | Daily Local MCP Server + `.daily/generated-skills/` (`SKILL.md`) |
| **Claude Code (ACP)** | `claude_acp` | `claude-agent-acp` | Daily Local MCP Server + `.daily/generated-skills/` (`SKILL.md`) |
| **Codex (ACP)** | `codex_acp` | `codex-acp` | Daily Local MCP Server + `.daily/generated-skills/` (`SKILL.md`) |
| **Custom ACP** | `custom_acp` | User-specified executable & args | Daily Local MCP Server + `.daily/generated-skills/` (`SKILL.md`) |

### Antigravity (ACP)

Daily invokes Antigravity directly via the official ACP interface (`agy acp`, requires `agy >= 1.5.0`) instead of reverse-proxying private endpoints or requiring `DAILY_ANTIGRAVITY_CLIENT_SECRET`:

- **Setup:** ensure `agy` (`>= 1.5.0`) is installed and signed in, then click **Check & Sync Models** in **Settings → Harnesses & providers → Antigravity (ACP)**. Daily runs an ACP `initialize` / `session/new` probe to discover live models and thinking levels automatically.
- **No private secret needed:** authentication and token refresh are managed by `agy` itself.

### How Plugins Work with ACP Harnesses

Existing Daily plugins require **zero code changes** to work with ACP harnesses:

1. **Daily Local MCP Server.** Daily uses the transports the Agent advertises for its ACP protocol version. Loopback HTTP uses `Host` and `Origin` validation and a random bearer token scoped to one Daily turn. The stdio bridge uses the same bearer token. MCP over ACP requires a connection to the advertised Daily server. Daily revokes tool access when the turn finishes or stops.
2. **Plugin tools.** Daily exposes tools from enabled plugins mounted to the selected Agent. Task lookup is limited to tasks linked to the current conversation and its mounted plugins. Plugin tool calls share Daily's SQLite task queue, approval cards, and workbench links.
3. **Projected skills.** Daily writes mounted plugin prompts, plugin skill contributions, tool guides, and personal prompts to `<workspace>/.daily/generated-skills/<slug>/SKILL.md`. The ACP prompt includes references to projected files. A full workspace projection writes the index at `.daily/antigravity-skills.json`.
4. **Permissions.** Daily delegates ACP permission prompts to its own gate when the request identifies the Daily server and a tool exposed to the current turn. In supervised and auto-accept-edits modes, Daily approves each plugin write, proposal, or workflow separately. MCP worker delegation is available in auto and full-access modes. Other ACP actions follow the Agent's permission setting.

## Model Providers (Daily Native & Plugin Tasks)

Model Providers configure LLM credentials for **Daily Native** agents and plugin background tasks (`model.invoke`, `agent.task.*`):

- **API Key providers:** Codex API (Responses), OpenAI compatible, Anthropic, and Gemini API.
- **Codex Login (unofficial):** reuses local Codex CLI credentials (`~/.codex/auth.json`) and optional `models_cache.json` / `config.toml` model sync.

> **Security:** Provider keys and external ACP harness commands are read only from user (`~/.daily/settings.json`) and local (`settings.local.json`) scopes; project-level `.daily/settings.json` definitions for `auth.configs` and `harnesses` are ignored so a cloned repository cannot redirect credentials or run arbitrary binaries.
