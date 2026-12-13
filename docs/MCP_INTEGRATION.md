# Chaty MCP Integration

Chaty integrates with the Model Context Protocol (MCP) through the official Codex App Server (`codex-cli 0.177.3+`) alongside an isolated Chaty policy layer in `~/.config/chaty/mcp.toml`.

## Protocol Methods Used
- `mcpServerStatus/list` (`detail: "full"`) — discovers configured servers, `runtimeStatus` (`notStarted`, `starting`, `connected`, `authenticationRequired`, `failed`, `cancelled`, `disabled`), `authStatus` (`unknown`, `unsupported`, `notLoggedIn`, `bearerToken`, `oAuth`), `httpUrl`/`httpOrigin`, `tools`, `resources`, `resourceTemplates`, `serverCapabilities`, `toolsError`.
- `mcpServer/oauth/login` & `mcpServer/oauthLogin/completed` — launches verified HTTPS OAuth login in the browser and tracks completion.
- `mcpServer/resource/read` — reads MCP resources safely for inspection.
- `mcpServer/tool/call` — executes explicit tool inspection calls when authorized.
- `config/mcpServer/reload` — reloads MCP server configuration in the active App Server.
- `mcpServer/startupStatus/updated` — live status updates during startup/auth changes.
- `mcpServer/elicitation/request` — interactive approval/elicitation prompt for MCP actions.

## Configuration Isolation
- Chaty never silently overwrites `~/.codex/config.toml`.
- Local Chaty MCP registrations, per-server enable/disable state, approval policy (`default: deny`), and env-var reference names are stored in `~/.config/chaty/mcp.toml` (`0600`).
- Syncing a Chaty-added MCP server into Codex (`config/value/write` + `config/mcpServer/reload`) requires explicit user confirmation in the UI/CLI and first creates a timestamped backup of `~/.codex/config.toml` when that file exists.
- Chaty-managed MCP servers can also be inspected or invoked directly from the `Integrations` screen and surfaced in conversations via Codex App Server's `mcpToolCall` items.

## MCP Apps & UI Resources
- When an `mcpToolCall` item includes `mcpAppResourceUri` / `mcpAppUi`, Chaty displays the resource URI, metadata, and a safe terminal-rendered text representation (via `mcpServer/resource/read` when authorized) and never executes arbitrary HTML or JavaScript.
