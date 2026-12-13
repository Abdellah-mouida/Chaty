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
    #[serde(default)]
    pub title_manual: bool,
    #[serde(default)]
    pub auto_named: bool,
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
    #[serde(default)]
    pub context_window: Option<i64>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuotaHealth {
    Healthy,
    Low,
    Critical,
    Exhausted,
    Unknown,
}

impl QuotaHealth {
    pub fn label(self) -> &'static str {
        match self {
            Self::Healthy => "Healthy",
            Self::Low => "Getting Low",
            Self::Critical => "Critically Low",
            Self::Exhausted => "Exhausted",
            Self::Unknown => "Unavailable",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateLimitWindowInfo {
    pub used_percent: f64,
    pub window_duration_mins: Option<i64>,
    pub resets_at: Option<i64>,
}

impl RateLimitWindowInfo {
    pub fn remaining_percent(&self) -> f64 {
        (100.0 - self.used_percent).clamp(0.0, 100.0)
    }

    pub fn health(&self) -> QuotaHealth {
        if self.used_percent >= 100.0 {
            QuotaHealth::Exhausted
        } else if self.used_percent >= 90.0 {
            QuotaHealth::Critical
        } else if self.used_percent >= 70.0 {
            QuotaHealth::Low
        } else {
            QuotaHealth::Healthy
        }
    }

    pub fn countdown_label(&self, now_ts: i64) -> Option<String> {
        let resets_at = self.resets_at?;
        let secs = resets_at - now_ts;
        if secs <= 0 {
            return Some("resetting now".to_string());
        }
        let days = secs / 86_400;
        let hours = (secs % 86_400) / 3_600;
        let mins = (secs % 3_600) / 60;
        if days > 0 {
            Some(format!("in {days}d {hours}h"))
        } else if hours > 0 {
            Some(format!("in {hours}h {mins}m"))
        } else {
            Some(format!("in {}m", mins.max(1)))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateLimitCategory {
    pub id: String,
    pub name: Option<String>,
    pub model_slug: Option<String>,
    pub rate_limit_reached_type: Option<String>,
    pub primary: Option<RateLimitWindowInfo>,
    pub secondary: Option<RateLimitWindowInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateLimitInfo {
    pub limit_id: Option<String>,
    pub limit_name: Option<String>,
    pub plan_type: Option<String>,
    pub normal_model_slug: Option<String>,
    pub rate_limit_reached_type: Option<String>,
    pub spend_control_reached: Option<bool>,
    pub has_credits: bool,
    pub unlimited_credits: bool,
    pub credits_balance: Option<String>,
    pub primary: Option<RateLimitWindowInfo>,
    pub secondary: Option<RateLimitWindowInfo>,
    pub ordinary_usage_allowed: Option<bool>,
    pub last_refreshed_at: Option<i64>,
    #[serde(default)]
    pub categories: Vec<RateLimitCategory>,
}

impl RateLimitInfo {
    pub fn health(&self) -> QuotaHealth {
        if self.ordinary_usage_allowed == Some(false)
            || self.rate_limit_reached_type.is_some()
            || self.spend_control_reached == Some(true)
        {
            return QuotaHealth::Exhausted;
        }
        if let Some(p) = &self.primary {
            return p.health();
        }
        if let Some(s) = &self.secondary {
            return s.health();
        }
        QuotaHealth::Unknown
    }

    pub fn is_exhausted(&self) -> bool {
        self.health() == QuotaHealth::Exhausted
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextUsageState {
    pub model_id: Option<String>,
    pub used_tokens: i64,
    pub max_context_tokens: Option<i64>,
    pub total_session_tokens: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_input_tokens: i64,
    pub reasoning_tokens: i64,
    pub is_exact: bool,
    pub last_updated_at: Option<i64>,
}

impl ContextUsageState {
    pub fn estimate_from_messages(
        model_id: Option<String>,
        messages: &[Message],
        known_max: Option<i64>,
    ) -> Self {
        let chars: usize = messages
            .iter()
            .filter(|m| !m.content.is_empty())
            .map(|m| m.content.chars().count() + 16)
            .sum();
        let est_tokens = (chars as i64) / 4;
        Self {
            model_id,
            used_tokens: est_tokens,
            max_context_tokens: known_max,
            total_session_tokens: est_tokens,
            input_tokens: est_tokens,
            output_tokens: 0,
            cached_input_tokens: 0,
            reasoning_tokens: 0,
            is_exact: false,
            last_updated_at: None,
        }
    }

    pub fn remaining_tokens(&self) -> Option<i64> {
        self.max_context_tokens
            .map(|max| (max - self.used_tokens).max(0))
    }

    pub fn usage_percent(&self) -> Option<f64> {
        let max = self.max_context_tokens?;
        if max <= 0 {
            return None;
        }
        Some(((self.used_tokens as f64) / (max as f64) * 100.0).clamp(0.0, 100.0))
    }

    pub fn health(&self) -> QuotaHealth {
        match self.usage_percent() {
            None => QuotaHealth::Unknown,
            Some(p) if p >= 95.0 => QuotaHealth::Exhausted,
            Some(p) if p >= 85.0 => QuotaHealth::Critical,
            Some(p) if p >= 65.0 => QuotaHealth::Low,
            Some(_) => QuotaHealth::Healthy,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DcpCompressionRecord {
    pub timestamp: i64,
    pub strategy: String,
    pub context_before: i64,
    pub context_after: Option<i64>,
    pub tokens_saved: Option<i64>,
    pub pruned_messages: usize,
    pub server_compacted: bool,
    pub note: String,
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

/// Returns true when a native conversation has completed at least 2 user/assistant exchanges,
/// has not been manually titled, and has not already been auto-named.
pub fn should_auto_name(conv: &Conversation, messages: &[Message]) -> bool {
    if conv.source != ConversationSource::Native || conv.title_manual || conv.auto_named {
        return false;
    }
    let user_count = messages
        .iter()
        .filter(|m| m.role == MessageRole::User && !m.content.trim().is_empty())
        .count();
    let assistant_count = messages
        .iter()
        .filter(|m| m.role == MessageRole::Assistant && !m.content.trim().is_empty())
        .count();
    user_count >= 2 && assistant_count >= 2
}

pub fn build_auto_title_prompt(messages: &[Message]) -> String {
    let mut excerpt = String::new();
    for m in messages
        .iter()
        .filter(|m| matches!(m.role, MessageRole::User | MessageRole::Assistant))
        .take(6)
    {
        let who = if m.role == MessageRole::User {
            "User"
        } else {
            "Assistant"
        };
        let snippet: String = m.content.trim().chars().take(280).collect();
        excerpt.push_str(&format!("{who}: {snippet}\n"));
    }
    format!(
        "Generate a concise, descriptive 3-to-6 word conversation title for the exchange below. \
         Output ONLY the title text, with no quotes, no markdown, and no trailing punctuation.\n\n{excerpt}"
    )
}

pub fn sanitize_generated_title(raw: &str) -> Option<String> {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .trim_end_matches(['.', ':', ';'])
        .trim();
    if first_line.is_empty() {
        return None;
    }
    let capped: String = first_line.chars().take(64).collect();
    Some(capped)
}
