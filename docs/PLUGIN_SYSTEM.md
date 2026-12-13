# Plugin System

Chaty uses MCP as its primary external tool protocol (`src/mcp.rs`) and layers a lightweight, permission-gated plugin catalog (`src/plugins.rs`, persisted in `~/.config/chaty/plugins.toml`) on top.

- No third-party code is executed automatically.
- Plugins declare `id`, `display_name`, `version`, `description`, `author`, `integration_type`, `required_permissions`, `dependencies`, `supported_capabilities`, and any `third_party_cost_note`.
- Plugins cannot be enabled without explicit user approval (`approved_by_user = true`), and external service fees/accounts are always disclosed clearly.
