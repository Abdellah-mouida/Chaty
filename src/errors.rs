use thiserror::Error;

#[derive(Debug, Error)]
pub enum ChatyError {
    #[error("Codex runtime unavailable: {0}")]
    RuntimeUnavailable(String),

    #[error("Runtime protocol error: {0}")]
    Protocol(String),

    #[error("Connection interrupted: {0}")]
    ConnectionInterrupted(String),

    #[error("Authentication required or expired: {0}")]
    AuthExpired(String),

    #[error("Account usage limit reached: {0}")]
    UsageLimitReached(String),

    #[error("Model unavailable: {0}")]
    ModelUnavailable(String),

    #[error("MCP authentication required for '{server}': {message}")]
    McpAuthRequired { server: String, message: String },

    #[error("MCP server '{server}' unavailable: {message}")]
    McpUnavailable { server: String, message: String },

    #[error("Clipboard unavailable: {0}")]
    ClipboardUnavailable(String),

    #[error("Import archive invalid: {0}")]
    ImportInvalid(String),

    #[error("Storage error: {0}")]
    Storage(String),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Security policy violation: {0}")]
    Security(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, ChatyError>;
