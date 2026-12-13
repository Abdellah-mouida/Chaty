# Security Policy

See [docs/SECURITY.md](docs/SECURITY.md) for the complete Chaty threat model and security controls.

## Summary
- ChatGPT authentication is delegated exclusively to the official Codex App Server; Chaty never asks for passwords, scrapes browser cookies, or stores ChatGPT tokens in SQLite.
- XDG directories use `0700` permissions; sensitive config and database files use `0600` atomic writes.
- ChatGPT ZIP imports validate paths, reject symlinks, and enforce strict compressed and decompressed byte caps.
- Tool execution and MCP actions default to conservative approval gating.
- Logs redact Bearer tokens, `sk-...` keys, authorization codes, and secret fields.
