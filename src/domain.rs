use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConversationSource {
    Native,
    Imported,
}

impl ConversationSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Imported => "imported",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "imported" => Self::Imported,
            _ => Self::Native,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    User,
    Assistant,
    System,
    Tool,
}

impl MessageRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
            Self::Tool => "tool",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "user" => Self::User,
            "assistant" => Self::Assistant,
            "tool" => Self::Tool,
            _ => Self::System,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conversation {
    pub id: String,
    pub source: ConversationSource,
    pub title: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub archived: bool,
    pub bookmarked: bool,
    pub continued_from_id: Option<String>,
    pub import_batch_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub metadata_json: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub conversation_id: String,
    pub seq: i64,
    pub role: MessageRole,
    pub content: String,
    pub raw_markdown: String,
    pub model: Option<String>,
    pub tool_name: Option<String>,
    pub tool_server: Option<String>,
    pub tool_status: Option<String>,
    pub mcp_app_uri: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct CodeBlockEntry {
    pub message_id: String,
    pub block_index: usize,
    pub language: String,
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub model: String,
    pub display_name: String,
    pub description: String,
    pub provider: String,
    pub hidden: bool,
    pub is_default: bool,
    pub default_reasoning_effort: Option<String>,
    pub supported_reasoning_efforts: Vec<String>,
    pub input_modalities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthStatus {
    Unknown,
    Unauthenticated,
    Authenticated {
        email: Option<String>,
        plan_type: Option<String>,
        workspace_name: Option<String>,
    },
    ApiKeyBlocked,
    Expired(String),
    RuntimeUnavailable(String),
}

/// Authoritative UI/application authentication state machine.
/// Every UI component (welcome screen, top bar, composer, model selector, settings)
/// consumes this single source of truth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthFlowState {
    Unauthenticated,
    StartingLogin,
    WaitingForBrowser {
        login_id: String,
        auth_url: String,
        browser_opened: bool,
        browser_open_error: Option<String>,
    },
    WaitingForDeviceCode {
        login_id: String,
        verification_url: String,
        user_code: String,
    },
    VerifyingAuthentication,
    Authenticated {
        email: Option<String>,
        plan_type: Option<String>,
        workspace_name: Option<String>,
    },
    RefreshingSession,
    ApiKeyBlocked,
    RuntimeUnavailable(String),
    AuthenticationExpired(String),
    AuthenticationError(String),
}

impl AuthFlowState {
    pub fn from_auth_status(status: AuthStatus) -> Self {
        match status {
            AuthStatus::Unknown => Self::RefreshingSession,
            AuthStatus::Unauthenticated => Self::Unauthenticated,
            AuthStatus::Authenticated {
                email,
                plan_type,
                workspace_name,
            } => Self::Authenticated {
                email,
                plan_type,
                workspace_name,
            },
            AuthStatus::ApiKeyBlocked => Self::ApiKeyBlocked,
            AuthStatus::Expired(msg) => Self::AuthenticationExpired(msg),
            AuthStatus::RuntimeUnavailable(msg) => Self::RuntimeUnavailable(msg),
        }
    }

    pub fn is_authenticated(&self) -> bool {
        matches!(self, Self::Authenticated { .. })
    }

    pub fn is_in_progress(&self) -> bool {
        matches!(
            self,
            Self::StartingLogin
                | Self::WaitingForBrowser { .. }
                | Self::WaitingForDeviceCode { .. }
                | Self::VerifyingAuthentication
                | Self::RefreshingSession
        )
    }

    pub fn active_login_id(&self) -> Option<&str> {
        match self {
            Self::WaitingForBrowser { login_id, .. }
            | Self::WaitingForDeviceCode { login_id, .. } => Some(login_id.as_str()),
            _ => None,
        }
    }

    pub fn account_label(&self) -> String {
        match self {
            Self::Authenticated {
                email, plan_type, ..
            } => {
                let who = email.as_deref().unwrap_or("ChatGPT");
                match plan_type.as_deref() {
                    Some(p) if !p.is_empty() && p != "unknown" => format!("{who} ({p})"),
                    _ => who.to_string(),
                }
            }
            Self::StartingLogin => "Starting login...".to_string(),
            Self::WaitingForBrowser { .. } => "Waiting for browser...".to_string(),
            Self::WaitingForDeviceCode { .. } => "Waiting for device code...".to_string(),
            Self::VerifyingAuthentication => "Verifying account...".to_string(),
            Self::RefreshingSession => "Checking auth...".to_string(),
            Self::ApiKeyBlocked => "API key blocked".to_string(),
            Self::Unauthenticated => "Not signed in".to_string(),
            Self::AuthenticationExpired(_) => "Session expired".to_string(),
            Self::AuthenticationError(_) => "Sign-in error".to_string(),
            Self::RuntimeUnavailable(_) => "Runtime offline".to_string(),
        }
    }

    pub fn status_badge(&self) -> &'static str {
        match self {
            Self::Authenticated { .. } => "SIGNED IN",
            Self::StartingLogin => "INITIALIZING",
            Self::WaitingForBrowser { .. } => "WAITING FOR BROWSER",
            Self::WaitingForDeviceCode { .. } => "DEVICE CODE",
            Self::VerifyingAuthentication => "VERIFYING",
            Self::RefreshingSession => "CHECKING",
            Self::ApiKeyBlocked => "API KEY BLOCKED",
            Self::Unauthenticated => "NOT SIGNED IN",
            Self::AuthenticationExpired(_) => "EXPIRED",
            Self::AuthenticationError(_) => "AUTH ERROR",
            Self::RuntimeUnavailable(_) => "OFFLINE",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateLimitWindowInfo {
    pub used_percent: f64,
    pub window_duration_mins: Option<i64>,
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateLimitInfo {
    pub limit_id: Option<String>,
    pub limit_name: Option<String>,
    pub plan_type: Option<String>,
    pub rate_limit_reached_type: Option<String>,
    pub primary: Option<RateLimitWindowInfo>,
    pub secondary: Option<RateLimitWindowInfo>,
    pub ordinary_usage_allowed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageLimitNotice {
    pub model: String,
    pub message: String,
    pub reset_at: Option<i64>,
    pub rate_limit_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub conversation_id: String,
    pub conversation_title: String,
    pub source: ConversationSource,
    pub message_id: String,
    pub snippet: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Disconnected,
    Starting,
    Connected {
        codex_home: String,
        user_agent: String,
    },
    Error(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ApprovalKind {
    CommandExecution {
        command: Option<String>,
        cwd: Option<String>,
        reason: Option<String>,
    },
    FileChange {
        reason: Option<String>,
        grant_root: Option<String>,
    },
    Permissions {
        reason: Option<String>,
        details: String,
    },
    McpElicitation {
        server_name: String,
        message: String,
        mode: Option<String>,
    },
    UserInput {
        questions_summary: String,
    },
}

#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub rpc_id: serde_json::Value,
    pub thread_id: Option<String>,
    pub turn_id: Option<String>,
    pub item_id: Option<String>,
    pub kind: ApprovalKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalChoice {
    AcceptOnce,
    AcceptForSession,
    Decline,
}
