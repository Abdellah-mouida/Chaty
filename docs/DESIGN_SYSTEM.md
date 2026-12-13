# Chaty Design System

## Visual Principles
- **Restrained & intentional**: Subtle separators and background elevation shifts (`#000000` background, `#05070B` / `#0A0D13` / `#11151D` surfaces, `#202A38` / `#111820` subtle borders) instead of heavy white outlines.
- **Recognizable brand mark**: Reusable colored `CHATY` ASCII wordmark (`src/ui/logo.rs`) with automatic compact fallback on narrow containers (`< 42` columns).
- **Keyboard-first + Native Terminal Selection default**: Consistent keyboard shortcuts (`Ctrl+K`, `Ctrl+B`, `Ctrl+N`, `Ctrl+P`, `Ctrl+M`, `Ctrl+T`, `Ctrl+,`, `Ctrl+X`, `y`, `Enter`, `Shift+Enter`, `/`) with **Native Terminal Selection** (`mouse_enabled = false`) enabled by default so users can drag-select and copy freely. Users may toggle **Chaty Mouse Controls** in **Settings → Keyboard & Mouse**.
- **Event-driven animations**: Lightweight Braille/arc spinners driven by the main Tokio event loop for runtime init, OAuth login, model loading, streaming generation (`◌ Generating`), active 13-state `AgentActivityState`, MCP operations, import, and search, with reduced-motion fallback (`◌`).
- **Responsive down to 80 columns**: Sidebar auto-collapses or overlays cleanly on narrow terminals; distraction-free mode toggles with `Ctrl+B`.

## Semantic Color Tokens
All UI components consume `ThemeColors` rather than hardcoded hex colors:
- `background`, `surface`, `surface_elevated`, `surface_active`
- `primary`, `primary_hover`, `accent_muted`
- `text_primary`, `text_secondary`, `text_muted`
- `border`, `border_subtle`, `border_active`
- `success`, `warning`, `error`, `info`
- `user_message`, `assistant_message`
- `code_background`, `selection_background`

## Built-in Themes & Chaty Default Accents
1. `Chaty Default` (`amoled.toml` — default, pure `#000000` black with 4 persisted accent variants scoped exclusively to Chaty Default via the Accent Selector modal & **Settings → Appearance → AMOLED Accent**: **Blue** `#3D8BFF`, **Orange** `#FF9F43`, **Pink** `#F472B6`, **Green** `#35C98A`)
2. `Chaty Kali Blue` (`kali-blue.toml`)
3. `Dracula` (`dracula.toml`)
4. `Nord` (`nord.toml`)
5. `Gruvbox Dark` (`gruvbox.toml`)
6. `Solarized Dark` (`solarized-dark.toml`)
7. `Light` (`light.toml`)

## OpenCode-Inspired Messaging & Code Blocks (v0.4.0)
- **Uniform Top Bar & Full-Width Message Bands**: The top bar uses a single uniform surface without text-sized box clutter. User (`You`), Tool, System, and Error messages render in consistent full-width surface bands with comfortable spacing; Agent (`Agent · <model>`) prose renders cleanly without box artifacts or permanent `[Copy]`/`[Markdown]` clutter.
- **Contextual Message Actions & Toasts**: Clicking any message opens a keyboard/mouse contextual action dialog (`Copy message`, `Copy as Markdown`, `Copy code block`, `View message text`, `Reuse in composer`); clipboard outcomes surface via auto-dismissing top-right toast notifications (`✓ Message copied` or actionable errors).
- **Dedicated Code-Block Cards**: Fenced code renders inside bordered syntax-highlighted cards (`┌─ lang ─── ⧉ Copy`) with preserved whitespace/indentation and raw-code copy.

## Quota & Context Status Semantics
- **Quota & Context Health**: Green (`success`, `<75%` quota / `<65%` context), Yellow/Orange (`warning`, low), Red (`error`, critical/exhausted), and Grey (`text_muted`, unavailable/unknown). Unavailable runtime values are never fabricated.

## Color Capability Degradation
- Respects `NO_COLOR` (disables ANSI/RGB colors, preserves bold/underline semantic cues).
- Detects `COLORTERM=truecolor|24bit` (RGB), 256-color (`xterm-256color`), and 16-color ANSI fallback, mapping hex tokens down gracefully.
