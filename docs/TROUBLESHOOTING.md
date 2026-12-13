# Troubleshooting

Run `chaty doctor` to inspect your environment.

- **`Codex CLI not found`:** Install `@openai/codex` user-locally (`npm install -g @openai/codex`) and ensure its `bin` folder is on your Zsh `PATH`.
- **`Usage limit reached`:** Your ChatGPT account plan's included allowance is exhausted. Wait until the reported reset window. Chaty intentionally does not fall back to paid API billing.
- **`Clipboard unavailable` on Wayland/Kali:** Install `wl-clipboard` (`wl-copy`) or `xclip`, or enable OSC52 in your terminal emulator.
- **Colors look washed out:** Ensure your terminal exports `COLORTERM=truecolor` or unset `NO_COLOR`.
