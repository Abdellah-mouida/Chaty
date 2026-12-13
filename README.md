# Chaty

A native, keyboard-first terminal AI conversation client for Linux, written in Rust.

> **Independent Software Notice:** Chaty is an independent open-source application and is **not** an official OpenAI product, nor is it developed, maintained, or endorsed by OpenAI. Chaty connects to your existing ChatGPT account via the official OpenAI Codex App Server (`codex app-server`), and model availability and usage allowances depend on your existing ChatGPT plan and OpenAI's service policies.

## Features

- **Account-Backed ChatGPT Access & Live Quota Intelligence:** Authenticates via official ChatGPT OAuth or Device Code through `codex app-server` (zero hidden API keys or paid fallback). Monitors `account/rateLimits/read` and live `account/rateLimits/updated` events with dynamic progress bars, remaining quota, reset countdowns, and semantic health colors across the top bar, sidebar, and Settings.
- **OpenCode-Inspired Messaging, Dedicated Code Blocks & Toasts:** Full-width semantic message bands (`You`, `Tool`, `System`, `Error`) and clean `Assistant` prose, dedicated syntax-highlighted code-block cards (`syntect`) with a top-right `⧉ Copy` button, contextual click/keyboard message action dialogs, and floating auto-dismissing toast notifications (`✓ Message copied` / errors).
- **Real Context-Window Tracking & Native DCP:** Discovers per-model context capacities, tracks authoritative `thread/tokenUsage/updated` counts (or clearly labeled estimates), and runs native Dynamic Context Pruning (`src/dcp.rs`) with configurable `210,000` / `150,000` thresholds, recent-turn & user/system protection, redundant/error tool pruning, and Codex `thread/compact/start` compaction.
- **Workspace Awareness & Enforced Permissions:** Detects the startup directory (`WorkspaceManager`) and git branch, enforces backend permission modes (`Deny`, `Ask Every Time`, `Allow Session`, `Allow Workspace`) for file read/create/write/modify, command execution, external paths, and MCP tools, protects `~/.config/chaty` & `~/.local/share/chaty`, and classifies conversational vs workspace intent (`Auto`, `Answer`, `Workspace`, `Command`).
- **Automatic Conversation Naming:** Automatically names new threads in a non-blocking background ephemeral turn after 2 completed exchanges while preserving manually renamed titles in SQLite.
- **Full-Screen Terminal UI (Keyboard + Mouse) & 12-Section Settings:** Built with Ratatui & Crossterm featuring the colored `CHATY` ASCII wordmark, collapsible sidebar, multiline composer, fuzzy command palette (`Ctrl+K`), search (`Ctrl+P`), 12-category Settings, mouse click/wheel navigation, event-driven loading animations, and responsive layout down to 80 columns.
- **Redesigned AMOLED Theme + 4 Accent Variants + Custom Themes:** Defaults to **Chaty AMOLED** (`#000000` background, subtle `#202A38` borders) with selectable **Blue**, **Orange**, **Pink**, and **Green** accents in **Settings → Appearance → AMOLED Accent**, plus Kali Blue, Dracula, Nord, Gruvbox Dark, Solarized Dark, Light, and High Contrast, with `NO_COLOR`, 256-color, and 16-color fallback.
- **First-Class Copy & Clipboard:** Auto-detects Wayland (`wl-copy`), X11 (`xclip`/`xsel`), and OSC52 (with tmux passthrough). Copy full responses (plain text or Markdown) or individual code blocks while preserving indentation and Unicode/Arabic text.
- **Official ChatGPT Export Importer & Continuation:** Safely imports ChatGPT `.zip` exports (with ZIP-traversal, symlink, and zip-bomb limits), indexes them in SQLite FTS5, keeps them read-only, and lets you preview & approve context before continuing in a new native thread.
- **MCP & Plugin Integrations:** Discovers and inspects Codex-configured MCP servers (`mcpServerStatus/list`), supports isolated local Chaty MCP entries (`~/.config/chaty/mcp.toml`), OAuth login, tool/resource inspection, and strict approval gating. Third-party MCP servers may carry their own external account/subscription requirements.

## Installation (User-Local, No Root Required)

```zsh
./install.zsh
```

This builds the release binary, installs it to `~/.local/bin/chaty`, creates secure XDG directories (`0700`), seeds default themes without overwriting user files, and verifies PATH/Zsh setup.

## Quick Start

```zsh
chaty            # Launch TUI
chaty login      # Sign in with your ChatGPT account
chaty status     # Check auth, runtime, and rate limits
chaty models     # List discovered models
chaty import ~/Downloads/chatgpt-export.zip
chaty doctor     # Verify Codex runtime, DB, clipboard, and XDG paths
```

## Documentation

- [Architecture](docs/ARCHITECTURE.md)
- [Security](docs/SECURITY.md)
- [Design System](docs/DESIGN_SYSTEM.md)
- [Authentication](docs/AUTHENTICATION.md)
- [Runtime Integration](docs/RUNTIME_INTEGRATION.md)
- [History Import](docs/HISTORY_IMPORT.md)
- [MCP Integration](docs/MCP_INTEGRATION.md)
- [Plugin System](docs/PLUGIN_SYSTEM.md)
- [Clipboard](docs/CLIPBOARD.md)
- [Troubleshooting](docs/TROUBLESHOOTING.md)
