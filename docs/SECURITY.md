# Chaty Security Model

## Threat Model & Trust Boundaries

Chaty handles untrusted external inputs across four boundaries:
1. **Codex App Server child process & model outputs**: Model tool calls, shell/file approval requests, and MCP outputs are untrusted.
2. **ChatGPT Export ZIP archives**: User-provided archives may contain path traversal (`../`), symlinks, zip bombs, oversized JSON, or malformed UTF-8.
3. **MCP servers & plugins**: Local stdio servers run with the user's OS privileges; remote HTTP servers use network endpoints and OAuth redirects.
4. **Local filesystem & clipboard**: Credentials, private conversations, and clipboard contents must not leak to logs, world-readable files, or shell commands.

## Controls

### Authentication & Credentials
- Authentication uses only the official Codex App Server `account/login/start` (`chatgpt` / `chatgptDeviceCode`) and `account/logout` flows.
- Chaty never prompts for passwords, scrapes browser cookies/profiles, or stores ChatGPT tokens in Chaty's SQLite database or config files.
- Existing `~/.codex/` credentials and settings are never overwritten.

### Filesystem & Storage
- XDG directories (`~/.config/chaty/`, `~/.local/share/chaty/`, `~/.cache/chaty/`) are created with mode `0700`.
- Sensitive config files (`config.toml`, `mcp.toml`, `plugins.toml`, `chaty.db`) are written with mode `0600` using atomic write-and-rename (same-directory temp file).
- All database access uses parameterized queries via `rusqlite` with transactional migrations and `PRAGMA foreign_keys = ON` + `PRAGMA journal_mode = WAL`.

### Safe ChatGPT ZIP Import
- Archive size limit: `512 MiB` compressed; per-entry decompressed cap (`256 MiB`) and total extracted JSON cap (`512 MiB`); max entry count (`4096`).
- Uses `zip::ZipArchive` `enclosed_name()` to reject `..`, null bytes, and absolute paths, and rejects symlinks (`entry.is_symlink()`).
- Reads `conversations.json` (and sharded `conversations-*.json` if present) directly from bounded memory streams without executing scripts or active content.
- Imported content is marked read-only data and never treated as trusted instructions.

### Workspace & Agent Permission Enforcement
- Startup working directory is detected from the launch `cwd` (`WorkspaceManager::detect_startup`) and never silently redirected to `$HOME`.
- Safe defaults: workspace reads are `Allow Workspace`; file creation, writes, modifications, and external filesystem paths default to `Deny`; command execution and MCP tools default to `Ask Every Time`.
- Backend `WorkspaceManager::authorize` enforces these rules on incoming Codex approval requests (`item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval`, `mcpServer/elicitation/request`), automatically declining denied operations and surfacing interactive approval prompts for gated actions.
- Protected Chaty paths (`~/.config/chaty`, `~/.local/share/chaty`) are unconditionally denied for agent write/modify/command operations so the agent cannot alter its own permission settings or database.

### Tool & MCP Permission Policy
- Chaty starts threads with conservative defaults (`approvalPolicy: "untrusted"` / `"on-request"`, `sandbox: "read-only"` unless user explicitly changes sandbox in settings).
- Server-initiated requests (`item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval`, `mcpServer/elicitation/request`) always surface an interactive modal approval prompt and default to decline on dismiss/Esc.
- Local stdio MCP servers validate executable paths, avoid shell interpolation (`Command::new` with explicit argv), clear/restrict inherited env, and store only env-var names (never plaintext secret values) in `mcp.toml`.
- Remote HTTP MCP endpoints require `https://` (except explicit loopback `http://127.0.0.1` / `http://localhost` warning), and OAuth authorization URLs are validated to be `https://` before opening in browser.

### Logging Redaction
- Diagnostic logs redact Bearer tokens, `sk-...` keys, authorization codes, cookies, OAuth URLs' query secrets, clipboard payloads, and message bodies by default.
