# Chaty

A native, keyboard-first terminal AI conversation client for Linux, written in Rust.

> **Independent Software Notice:** Chaty is an independent open-source application and is **not** an official OpenAI product, nor is it developed, maintained, or endorsed by OpenAI. Chaty connects to your existing ChatGPT account via the official OpenAI Codex App Server (`codex app-server`), and model availability and usage allowances depend on your existing ChatGPT plan and OpenAI's service policies.

## Features

- **Account-Backed ChatGPT Access, Multi-Account Profiles & Live Quota Intelligence:** Authenticates via official ChatGPT OAuth or Device Code through `codex app-server` (zero hidden API keys or paid fallback). Supports multiple manually switched accounts using isolated `CODEX_HOME` profiles with independent status & quota tracking (no quota-evasion rotation), plus live `account/rateLimits/read` and `account/rateLimits/updated` progress bars and reset countdowns.
- **OpenCode-Inspired Messaging, Dedicated Code Blocks, Agent Attribution & Toasts:** Unified top bar background, full-width `You` message bands, clean `Agent · <model>` prose, dedicated syntax-highlighted code-block cards (`syntect`) with a top-right `⧉ Copy` button, contextual click/keyboard message action dialogs, and floating auto-dismissing toast notifications (`✓ Message copied` / errors).
- **Agent Execution Controls, Structured TODOs & Approval Dialogs:** Live 13-state `AgentActivityState` indicator, reliable `Esc` / `Ctrl+X` / `/cancel` turn & process-group cancellation, structured SQLite-backed session TODO lists (`turn/plan/updated` + sidebar + `/todo` inspector), and a compact OpenCode-inspired approval modal with safe `Yes`/`Deny` default focus.
- **Composer Slash Commands:** Typing `/` opens interactive command suggestions (`/new`, `/sessions`, `/switch`, `/rename`, `/delete`, `/archive`, `/settings`, `/models`, `/accounts`, `/quota`, `/workspace`, `/context`, `/compact`, `/dcp`, `/dcp run`, `/todo`, `/cancel`, `/help`).
- **Real Context-Window Tracking & Native DCP:** Discovers per-model context capacities, tracks authoritative `thread/tokenUsage/updated` counts (or clearly labeled estimates), and runs native Dynamic Context Pruning (`src/dcp.rs`) with configurable `210,000` / `150,000` thresholds, recent-turn & user/system protection, redundant/error tool pruning, and Codex `thread/compact/start` compaction.
- **Workspace Awareness & Enforced Permissions:** Detects the startup directory (`WorkspaceManager`) and git branch, enforces backend permission modes (`Deny`, `Ask Every Time`, `Allow Session`, `Allow Workspace`) for file read/create/write/modify, command execution, external paths, and MCP tools, protects `~/.config/chaty` & `~/.local/share/chaty`, and classifies conversational vs workspace intent (`Auto`, `Answer`, `Workspace`, `Command`).
- **Automatic Conversation Naming:** Automatically names new threads in a non-blocking background ephemeral turn after 2 completed exchanges while preserving manually renamed titles in SQLite.
- **Native Terminal Selection Default & 12-Section Settings:** Defaults to **Native Terminal Selection** (`mouse_enabled = false`) so drag-select & copy works normally without modifier keys, with an opt-in **Chaty Mouse Controls** toggle in **Settings → Keyboard & Mouse**, colored `CHATY` ASCII wordmark, collapsible sidebar, multiline composer, fuzzy command palette (`Ctrl+K`), search (`Ctrl+P`), and 12-category Settings.
- **Chaty Default Theme + 4 Accent Variants + Custom Themes:** Defaults to **Chaty Default** (`amoled.toml`, `#000000` background, subtle `#202A38` borders) with selectable **Blue**, **Orange**, **Pink**, and **Green** accents scoped exclusively to Chaty Default, plus Kali Blue, Dracula, Nord, Gruvbox Dark, Solarized Dark, and Light, with `NO_COLOR`, 256-color, and 16-color fallback. Accent changes immediately update every accent-driven component while semantic quota/error states stay unchanged.
- **Interactive Sessions & OpenCode Discovery:** The sidebar supports mouse and `Up`/`Down`/`Enter` session switching, plus an `OC` tab that discovers real current-workspace OpenCode sessions, opens them read-only with preserved order/roles/tool context (secrets redacted), and safely continues by creating a new Chaty/Codex thread under normal approval rules.
- **Workspace Path & Responsive Footer:** The top bar shows a themed folder icon and the full absolute workspace path with resize-aware middle ellipsis; clicking it copies the full path. Footer shortcuts use bold active-accent keys with muted readable descriptions.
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
