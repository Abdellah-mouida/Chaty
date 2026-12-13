# Runtime Integration

Chaty isolates all Codex communication inside `src/codex.rs`.

- **Transport:** `codex app-server --listen stdio://` over newline-delimited JSON-RPC.
- **Handshake:** `initialize` (`clientInfo`, `capabilities.experimentalApi = true`) -> `initialized`.
- **Core Methods:** `account/read`, `account/login/start`, `account/login/cancel`, `account/logout`, `account/rateLimits/read`, `model/list`, `thread/start`, `thread/resume`, `thread/list`, `thread/read`, `thread/name/set`, `thread/archive`, `thread/unarchive`, `thread/delete`, `thread/compact/start`, `thread/inject_items`, `turn/start`, `turn/interrupt`, `mcpServerStatus/list`, `mcpServer/oauth/login`, `mcpServer/resource/read`, `mcpServer/tool/call`, `config/mcpServer/reload`.
- **Token, Compaction & Rate-Limit Notifications:** `account/rateLimits/updated`, `thread/tokenUsage/updated` (used for authoritative context-window tracking), and `item/completed` (`contextCompaction`).
- **Server Approval Requests:** `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval`, `mcpServer/elicitation/request`, `item/tool/requestUserInput`.
- **Clean Shutdown:** Kills and reaps child processes on exit.
