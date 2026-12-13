# Contributing to Chaty

Thank you for contributing to Chaty!

## Principles
- **Security & Billing Honesty:** Never add API-key fallbacks, credential scraping, or hidden paid providers.
- **Minimalism:** Keep modules focused, avoid unnecessary dependencies, and maintain test coverage for security, protocol, clipboard, and UI paths.

## Development Workflow
```zsh
cargo test
cargo clippy --all-targets
```

Run `chaty doctor` after local changes to verify runtime, SQLite, and clipboard integration on Linux.
