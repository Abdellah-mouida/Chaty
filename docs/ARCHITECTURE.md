# Chaty Architecture

Chaty is an independent, native Linux terminal AI conversation client written in Rust. It communicates with an existing ChatGPT account through the official OpenAI Codex App Server (`codex app-server`) over stdio JSON-RPC (JSONL). Chaty does not use OpenAI branding, does not require a separate OpenAI API key, and never falls back to paid API providers.

## High-Level Layers

```text
  User (Terminal / Zsh)
          |
          v
    src/cli.rs (Clap CLI & subcommands)
          |
          v
    src/app.rs (Async event loop: Terminal + Runtime + Background tasks)
      ├── src/ui/          Ratatui TUI (Welcome, OpenCode-inspired Chat, Sidebar, Composer, Toasts, 12-Section Settings)
      ├── src/workspace.rs Startup CWD workspace detection, git branch, intent classification & permission enforcement
      ├── src/dcp.rs       Native Dynamic Context Pruning engine + Codex `thread/compact/start` integration
      ├── src/theme.rs     Semantic theme tokens + 8 built-in themes + 4 AMOLED accents + NO_COLOR / 256 / ANSI fallback
      ├── src/clipboard.rs Wayland (wl-copy), X11 (xclip/xsel), OSC52, availability fallback
      ├── src/history.rs   Official ChatGPT ZIP export importer + safe extraction + context continuation
      ├── src/storage.rs   SQLite (rusqlite bundled) with WAL, migrations (001/002), FTS5 search, manual-title locks
      ├── src/mcp.rs       MCP server registry, approval gating, capability & status model
      ├── src/plugins.rs   Plugin manifest registry & permission-gated integration adapter
      ├── src/security.rs  XDG 0700/0600 paths, atomic writes, path validation, log redaction
      └── src/codex.rs     Isolated Codex App Server process manager & JSON-RPC stdio client
                |
                v
         codex app-server (JSONL stdio)
```

## Key Design Decisions

1. **Strict Protocol Isolation (`src/codex/`)**: All JSON-RPC request IDs, `initialize`/`initialized` handshake, notifications, and server-initiated approval requests live behind `CodexAdapter` / `CodexProcessManager`. UI modules consume strongly typed domain events (`AppEvent`).
2. **Account-Only Billing Model**: Chaty only initiates `account/login/start` with `type: "chatgpt"` or `type: "chatgptDeviceCode"`. It never sets `apiKey` login, never injects `OPENAI_API_KEY`, and halts turns cleanly on `usageLimitExceeded` / `rateLimitExceeded` with verified `account/rateLimits/read` data.
3. **Three Conversation Sources**:
   - **Native Runtime Threads**: Managed by App Server (`thread/start`, `thread/resume`, `thread/list`, `thread/read`, `thread/name/set`, `thread/archive`, `thread/delete`) and cached/indexed in SQLite for fast search and bookmarks.
   - **Imported ChatGPT Exports**: Parsed from official `conversations.json` inside validated ZIP archives, stored read-only in SQLite under `source = 'imported'`.
   - **Continued Imported Context**: Explicitly previewed and approved by the user before creating a new native thread (`thread/start`) and sending selected context or injecting context via `thread/inject_items` / initial prompt, linked back to the source import ID.
4. **Lightweight Event Loop**: Tokio `select!` over Crossterm `EventStream`, Codex JSONL notifications/requests, and bounded async task results (clipboard, import, DB), keeping idle RAM low on ~4 GB Linux systems.
