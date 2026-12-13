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
      ├── src/ui/          Ratatui TUI (Welcome, Chat, Sidebar, Composer, Palette, Integrations, Settings, Help)
      ├── src/theme/       Semantic theme tokens + 8 built-in themes + NO_COLOR / 256 / ANSI fallback
      ├── src/clipboard/   Wayland (wl-copy), X11 (xclip/xsel), OSC52, availability fallback
      ├── src/history/     Official ChatGPT ZIP export importer + safe extraction + context continuation
      ├── src/storage/     SQLite (rusqlite bundled) with WAL, migrations, FTS5/LIKE search
      ├── src/mcp/         MCP server registry, approval gating, capability & status model
      ├── src/plugins/     Plugin manifest registry & permission-gated integration adapter
      ├── src/security/    XDG 0700/0600 paths, atomic writes, path validation, log redaction
      └── src/codex/       Isolated Codex App Server process manager & JSON-RPC stdio client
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
