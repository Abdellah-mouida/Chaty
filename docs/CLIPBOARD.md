# Clipboard Subsystem

Implemented in `src/clipboard.rs` behind `trait ClipboardProvider`:

1. **Wayland (`wl-copy`)**: Active when `WAYLAND_DISPLAY` is set and `wl-copy` is on `PATH`.
2. **X11 (`xclip` / `xsel`)**: Active when `DISPLAY` is set and `xclip` or `xsel` is on `PATH`.
3. **OSC52**: Terminal escape sequence fallback (`\e]52;c;<base64>\a`, wrapped for tmux when `$TMUX` is set), bounded to 1 MiB.

All external clipboard invocations pass explicit arguments and stdin pipes without shell interpolation, never log copied text, and show confirmation in the UI only after the operation succeeds.
