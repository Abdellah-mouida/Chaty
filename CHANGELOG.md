# Changelog

## 0.2.0 (2026-12-12)
- **Authentication State Machine & Sync Fix:** Fixed `account/updated` notification parsing (`authMode`/`planType` vs nested `account`), added an explicit `AuthFlowState` machine (`Unauthenticated`, `StartingLogin`, `WaitingForBrowser`, `VerifyingAuthentication`, `Authenticated`, `RefreshingSession`, `AuthenticationExpired`, `AuthenticationError`), non-blocking background login flow with step-by-step progress UI, fallback `account/read` polling, and mandatory auth gate before entering the main chat interface.
- **Chaty ASCII Logo:** Added a reusable colored ASCII wordmark component (`src/ui/logo.rs`) with automatic compact fallback for narrow terminals (`< 80` columns).
- **AMOLED & High Contrast Redesign + 4 AMOLED Accents:** Refined default AMOLED theme (`#000000` background, `#05070B`/`#0A0D13`/`#11151D` surfaces, subtle `#202A38`/`#111820` borders), removed heavy white borders from High Contrast, and added 4 selectable persisted AMOLED accents (`AMOLED Blue`, `AMOLED Orange`, `AMOLED Pink`, `AMOLED Green`).
- **Full Mouse Support:** Added Crossterm mouse capture with hit-tested clicks on sidebar tabs/conversations/actions, message copy buttons, code blocks, composer focus, dialogs, settings/accent swatches, and scroll wheel navigation without breaking drag selection or clean terminal restore.
- **Loading Animations & Colored UI Polish:** Added event-driven Braille/pulse spinners for runtime initialization, authentication, model loading, response generation (`Generating` indicator), MCP operations, imports, and search with reduced-motion fallback.

## 0.1.0 (2026-12-12)
- Initial release of Chaty native terminal AI conversation client.
- Integrated official Codex App Server (`codex app-server`) stdio JSON-RPC lifecycle, ChatGPT OAuth & Device Code login, model discovery, thread management, streaming responses, and usage-limit enforcement.
- Added SQLite (`rusqlite` bundled) persistence with WAL, migrations, FTS5 search, bookmarks, and archiving.
- Added safe ChatGPT ZIP export importer and consent-gated context continuation into new threads.
- Added multi-provider clipboard service (Wayland `wl-copy`, X11 `xclip`/`xsel`, OSC52).
- Added 8 built-in themes defaulting to Chaty AMOLED with `NO_COLOR` and ANSI fallback.
- Added MCP integration manager, approval modal, and permission-gated plugin registry.
- Added CLI subcommands and user-local Zsh installer (`install.zsh`).
