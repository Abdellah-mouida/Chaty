use std::collections::{HashMap, HashSet};
use std::time::Instant;

use ratatui::layout::Rect;

use crate::clipboard::ClipboardDiagnostics;
use crate::config::{AmoledAccent, AppConfig};
use crate::dcp::DcpEngine;
use crate::domain::{
    AccountProfile, AgentActivityState, ApprovalKind, AuthFlowState, CodeBlockEntry,
    ConnectionState, ContextUsageState, Conversation, ConversationSource, Message, MessageRole,
    ModelInfo, PendingApproval, RateLimitInfo, SearchHit, TodoItem, UsageLimitNotice,
};
use crate::markdown::extract_code_blocks;
use crate::mcp::UnifiedMcpServer;
use crate::plugins::InstalledPluginState;
use crate::ui::anim::AnimationState;
use crate::ui::composer::Composer;
use crate::ui::slash::{SlashCommand, filter_slash_commands};
use crate::workspace::{TurnIntent, WorkspaceManager};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Welcome,
    Main,
    Integrations,
    Settings,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainFocus {
    Composer,
    Sidebar,
    Messages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarFilter {
    Recents,
    Imported,
    OpenCode,
    Bookmarks,
    Archived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsCategory {
    General,
    Appearance,
    Models,
    Accounts,
    Quota,
    Context,
    Dcp,
    Workspace,
    AgentPermissions,
    Mcp,
    KeyboardAndMouse,
    Advanced,
}

impl SettingsCategory {
    pub const ALL: &'static [SettingsCategory] = &[
        Self::General,
        Self::Appearance,
        Self::Models,
        Self::Accounts,
        Self::Quota,
        Self::Context,
        Self::Dcp,
        Self::Workspace,
        Self::AgentPermissions,
        Self::Mcp,
        Self::KeyboardAndMouse,
        Self::Advanced,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Models => "Models",
            Self::Accounts => "Accounts",
            Self::Quota => "Quota",
            Self::Context => "Context",
            Self::Dcp => "DCP",
            Self::Workspace => "Workspace",
            Self::AgentPermissions => "Agent Permissions",
            Self::Mcp => "MCP",
            Self::KeyboardAndMouse => "Keyboard & Mouse",
            Self::Advanced => "Advanced",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationsTab {
    McpServers,
    Plugins,
}

#[derive(Debug, Clone)]
pub enum Modal {
    CommandPalette {
        query: String,
        selected: usize,
    },
    ModelSelector {
        selected: usize,
    },
    ThemeSelector {
        selected: usize,
    },
    AccentSelector {
        selected: usize,
    },
    Search {
        query: String,
        hits: Vec<SearchHit>,
        selected: usize,
    },
    ImportArchive {
        path_input: String,
        error: Option<String>,
    },
    ContinueImport {
        source_conv_id: String,
        source_title: String,
        messages: Vec<Message>,
        selected_map: HashMap<usize, bool>,
        cursor: usize,
        preview_text: String,
    },
    Approval {
        req: PendingApproval,
        selected: usize,
    },
    AddMcpServer {
        is_http: bool,
        name: String,
        endpoint_or_cmd: String,
        args_or_oauth: String,
        env_vars: String,
        active_field: usize,
        error: Option<String>,
    },
    McpInspect {
        server_name: String,
    },
    DeviceCodeAuth {
        verification_url: String,
        user_code: String,
    },
    RenameConversation {
        conv_id: String,
        title_input: String,
    },
    MessageActions {
        message_idx: usize,
        selected: usize,
    },
    MessageTextPreview {
        message_idx: usize,
        scroll: usize,
    },
    ChangeWorkspace {
        path_input: String,
        error: Option<String>,
    },
    DcpThresholdEdit {
        max_input: String,
        min_input: String,
        active_field: usize,
        error: Option<String>,
    },
    ConfirmDeleteConversation {
        conv_id: String,
        title: String,
        selected: usize,
    },
    TodoInspector {
        selected: usize,
    },
    AddAccount {
        label_input: String,
        error: Option<String>,
    },
    RenameAccount {
        account_id: String,
        label_input: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageActionKind {
    CopyPlain,
    CopyMarkdown,
    CopyCodeBlock(usize),
    ViewText,
    ReuseInComposer,
}

pub fn approval_default_selected(
    req: &PendingApproval,
    workspace: &crate::workspace::WorkspaceManager,
) -> usize {
    match &req.kind {
        ApprovalKind::FileChange { reason, grant_root } => {
            let outside_ws = grant_root
                .as_deref()
                .is_some_and(|r| !workspace.is_inside_workspace(std::path::Path::new(r)));
            let destructive = reason.as_deref().is_some_and(|r| {
                let l = r.to_lowercase();
                l.contains("delete")
                    || l.contains("remove")
                    || l.contains("overwrite")
                    || l.contains("outside")
            });
            if outside_ws || destructive {
                2 // Deny focused for unsafe/external file operations
            } else {
                0 // Yes focused for ordinary workspace file operations (explicit Enter/Click still required)
            }
        }
        ApprovalKind::UserInput { .. } => 0,
        ApprovalKind::CommandExecution { .. }
        | ApprovalKind::Permissions { .. }
        | ApprovalKind::McpElicitation { .. } => 2, // Deny focused by default
    }
}

pub fn message_actions_for(msg: &Message) -> Vec<(MessageActionKind, String)> {
    let mut actions = vec![
        (MessageActionKind::CopyPlain, "Copy message".to_string()),
        (
            MessageActionKind::CopyMarkdown,
            "Copy as Markdown".to_string(),
        ),
    ];
    let blocks = extract_code_blocks(&msg.id, &msg.raw_markdown);
    for (idx, blk) in blocks.iter().enumerate() {
        actions.push((
            MessageActionKind::CopyCodeBlock(idx),
            format!("Copy code block #{} ({})", idx + 1, blk.language),
        ));
    }
    actions.push((
        MessageActionKind::ViewText,
        "Select / Inspect message text".to_string(),
    ));
    if msg.role == MessageRole::User {
        actions.push((
            MessageActionKind::ReuseInComposer,
            "Copy into composer".to_string(),
        ));
    }
    actions
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub message: String,
    pub is_error: bool,
    pub expires_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteAction {
    NewChat,
    RenameChat,
    Search,
    SelectModel,
    SelectTheme,
    RefreshQuota,
    RefreshOpenCode,
    CompactContext,
    ToggleExecutionMode,
    CopyResponse,
    CopyMarkdown,
    CopyCodeBlock,
    ImportHistory,
    ContinueImported,
    Integrations,
    Settings,
    ToggleSidebar,
    CycleAmoledAccent,
    Help,
    Logout,
    Quit,
}

pub struct PaletteCommand {
    pub label: &'static str,
    pub shortcut: &'static str,
    pub action: PaletteAction,
}

pub const PALETTE_COMMANDS: &[PaletteCommand] = &[
    PaletteCommand {
        label: "New Chat",
        shortcut: "Ctrl+N",
        action: PaletteAction::NewChat,
    },
    PaletteCommand {
        label: "Rename Active Conversation",
        shortcut: "",
        action: PaletteAction::RenameChat,
    },
    PaletteCommand {
        label: "Search Conversations",
        shortcut: "Ctrl+P",
        action: PaletteAction::Search,
    },
    PaletteCommand {
        label: "Select Model",
        shortcut: "Ctrl+M",
        action: PaletteAction::SelectModel,
    },
    PaletteCommand {
        label: "Refresh Quota & Usage Limits",
        shortcut: "",
        action: PaletteAction::RefreshQuota,
    },
    PaletteCommand {
        label: "Refresh OpenCode Sessions (Current Workspace)",
        shortcut: "",
        action: PaletteAction::RefreshOpenCode,
    },
    PaletteCommand {
        label: "Run DCP / Compact Context Now",
        shortcut: "",
        action: PaletteAction::CompactContext,
    },
    PaletteCommand {
        label: "Cycle Agent Execution Mode (Auto / Answer / Workspace / Command)",
        shortcut: "",
        action: PaletteAction::ToggleExecutionMode,
    },
    PaletteCommand {
        label: "Change Theme",
        shortcut: "Ctrl+T",
        action: PaletteAction::SelectTheme,
    },
    PaletteCommand {
        label: "Cycle AMOLED Accent (Blue / Orange / Pink / Green)",
        shortcut: "",
        action: PaletteAction::CycleAmoledAccent,
    },
    PaletteCommand {
        label: "Copy Agent Response (Plain Text)",
        shortcut: "y",
        action: PaletteAction::CopyResponse,
    },
    PaletteCommand {
        label: "Copy Agent Response (Markdown)",
        shortcut: "Ctrl+Shift+C",
        action: PaletteAction::CopyMarkdown,
    },
    PaletteCommand {
        label: "Copy Focused Code Block",
        shortcut: "c",
        action: PaletteAction::CopyCodeBlock,
    },
    PaletteCommand {
        label: "Import ChatGPT Export (.zip)",
        shortcut: "",
        action: PaletteAction::ImportHistory,
    },
    PaletteCommand {
        label: "Continue Imported Conversation in New Thread",
        shortcut: "",
        action: PaletteAction::ContinueImported,
    },
    PaletteCommand {
        label: "Integrations & MCP Servers",
        shortcut: "",
        action: PaletteAction::Integrations,
    },
    PaletteCommand {
        label: "Settings",
        shortcut: "Ctrl+,",
        action: PaletteAction::Settings,
    },
    PaletteCommand {
        label: "Toggle Sidebar",
        shortcut: "Ctrl+B",
        action: PaletteAction::ToggleSidebar,
    },
    PaletteCommand {
        label: "Keyboard Shortcuts & Help",
        shortcut: "F1",
        action: PaletteAction::Help,
    },
    PaletteCommand {
        label: "Sign Out of ChatGPT Account",
        shortcut: "",
        action: PaletteAction::Logout,
    },
    PaletteCommand {
        label: "Quit Chaty",
        shortcut: "Ctrl+Q",
        action: PaletteAction::Quit,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsToggle {
    SignInBrowser,
    SignInDevice,
    SignOut,
    AddAccount,
    SwitchSelectedAccount,
    RenameSelectedAccount,
    RemoveSelectedAccount,
    RefreshQuota,
    OpenModels,
    OpenThemes,
    OpenAccentSelector,
    ToggleAutoNaming,
    ToggleSidebar,
    ToggleAnimations,
    ToggleMouse,
    ToggleDcpEnabled,
    ToggleDcpAutoCompress,
    CycleDcpStrategy,
    ToggleDcpNotifications,
    EditDcpThresholds,
    CompactContextNow,
    ResetDcpDefaults,
    ChangeWorkspace,
    CycleExecutionMode,
    CyclePermRead,
    CyclePermCreate,
    CyclePermWrite,
    CyclePermModify,
    CyclePermCommands,
    CyclePermExternal,
    CyclePermMcp,
    ImportArchive,
    OpenIntegrations,
    BackToMain,
}

#[derive(Debug, Clone, Default)]
pub struct UiLayoutAreas {
    pub top_bar_model: Option<Rect>,
    pub top_bar_account: Option<Rect>,
    pub top_bar_theme: Option<Rect>,
    pub top_bar_quota: Option<Rect>,
    pub top_bar_workspace: Option<Rect>,
    pub top_bar_cancel_btn: Option<Rect>,

    pub welcome_browser_btn: Option<Rect>,
    pub welcome_device_btn: Option<Rect>,
    pub welcome_copy_url_btn: Option<Rect>,
    pub welcome_cancel_btn: Option<Rect>,

    pub sidebar_area: Option<Rect>,
    pub sidebar_new_chat_btn: Option<Rect>,
    pub sidebar_tabs: Vec<(SidebarFilter, Rect)>,
    pub sidebar_items: Vec<(usize, Rect)>,
    pub sidebar_todo_items: Vec<(usize, Rect)>,
    pub sidebar_quota_area: Option<Rect>,
    pub sidebar_nav_integrations: Option<Rect>,
    pub sidebar_nav_settings: Option<Rect>,
    pub sidebar_nav_help: Option<Rect>,

    pub chat_area: Option<Rect>,
    pub context_bar_area: Option<Rect>,
    pub message_rows: Vec<(usize, Rect)>,
    pub code_block_copy: Vec<(usize, Rect)>,

    pub composer_area: Option<Rect>,
    pub composer_send_btn: Option<Rect>,
    pub slash_items: Vec<(usize, Rect)>,

    pub modal_area: Option<Rect>,
    pub modal_items: Vec<(usize, Rect)>,
    pub modal_confirm_btn: Option<Rect>,
    pub modal_cancel_btn: Option<Rect>,

    pub settings_categories: Vec<(SettingsCategory, Rect)>,
    pub settings_accent_swatches: Vec<(AmoledAccent, Rect)>,
    pub settings_toggles: Vec<(SettingsToggle, Rect)>,
    pub accounts_rows: Vec<(usize, Rect)>,

    pub integrations_tabs: Vec<(IntegrationsTab, Rect)>,
    pub integrations_items: Vec<(usize, Rect)>,
    pub integrations_back_btn: Option<Rect>,
    pub help_back_btn: Option<Rect>,
}

impl UiLayoutAreas {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

pub fn rect_contains(r: Rect, col: u16, row: u16) -> bool {
    col >= r.x
        && col < r.x.saturating_add(r.width)
        && row >= r.y
        && row < r.y.saturating_add(r.height)
}

pub struct UiState {
    pub screen: Screen,
    pub focus: MainFocus,
    pub sidebar_filter: SidebarFilter,
    pub sidebar_selected: usize,
    pub sidebar_visible: bool,

    pub config: AppConfig,
    pub connection: ConnectionState,
    pub auth: AuthFlowState,
    pub rate_limits: Option<RateLimitInfo>,
    pub usage_limit_notice: Option<UsageLimitNotice>,
    pub models: Vec<ModelInfo>,
    pub model_load_error: Option<String>,
    pub selected_model: Option<String>,
    pub context_usage: ContextUsageState,
    pub dcp_engine: DcpEngine,
    pub workspace: WorkspaceManager,
    pub last_turn_intent: Option<TurnIntent>,
    pub activity: AgentActivityState,
    pub active_command_output: String,
    pub auto_naming_in_flight: HashSet<String>,

    pub accounts: Vec<AccountProfile>,
    pub accounts_selected: usize,
    pub active_account_id: String,

    pub todos: Vec<TodoItem>,
    pub todo_selected: usize,
    pub slash_selected: usize,
    pub slash_dismissed: bool,
    pub cancelling: bool,

    pub conversations: Vec<Conversation>,
    pub opencode_sessions: Vec<crate::opencode::OpenCodeSession>,
    pub opencode_message_counts: std::collections::HashMap<String, usize>,
    pub loading_opencode: bool,
    pub active_conversation: Option<Conversation>,
    pub messages: Vec<Message>,
    pub focused_message_idx: Option<usize>,
    pub focused_code_block_idx: Option<usize>,
    pub extracted_code_blocks: Vec<CodeBlockEntry>,
    pub chat_scroll_from_bottom: usize,

    pub streaming_turn_id: Option<String>,
    pub streaming_buffer: String,
    pub streaming_reasoning: String,

    pub composer: Composer,
    pub modal: Option<Modal>,

    pub mcp_servers: Vec<UnifiedMcpServer>,
    pub plugins: Vec<InstalledPluginState>,
    pub integrations_tab: IntegrationsTab,
    pub integrations_selected: usize,

    pub settings_category: SettingsCategory,
    pub settings_item_selected: usize,
    pub clipboard_diag: ClipboardDiagnostics,
    pub available_themes: Vec<(String, String)>,

    pub anim: AnimationState,
    pub layout: UiLayoutAreas,
    pub mouse_down_pos: Option<(u16, u16)>,

    pub toast: Option<Toast>,
    pub welcome_status: Option<String>,
}

impl UiState {
    pub fn new(
        config: AppConfig,
        clipboard_diag: ClipboardDiagnostics,
        available_themes: Vec<(String, String)>,
    ) -> Self {
        let sidebar_visible = config.appearance.show_sidebar;
        let selected_model = config.selected_model.clone();
        let reduced_motion = !config.appearance.animations;
        Self {
            screen: Screen::Welcome,
            focus: MainFocus::Composer,
            sidebar_filter: SidebarFilter::Recents,
            sidebar_selected: 0,
            sidebar_visible,
            config,
            connection: ConnectionState::Starting,
            auth: AuthFlowState::RefreshingSession,
            rate_limits: None,
            usage_limit_notice: None,
            models: Vec::new(),
            model_load_error: None,
            selected_model,
            context_usage: ContextUsageState::default(),
            dcp_engine: DcpEngine::default(),
            workspace: WorkspaceManager::detect_startup(),
            last_turn_intent: None,
            activity: AgentActivityState::Idle,
            active_command_output: String::new(),
            auto_naming_in_flight: HashSet::new(),
            accounts: Vec::new(),
            accounts_selected: 0,
            active_account_id: "default".to_string(),
            todos: Vec::new(),
            todo_selected: 0,
            slash_selected: 0,
            slash_dismissed: false,
            cancelling: false,
            conversations: Vec::new(),
            opencode_sessions: Vec::new(),
            opencode_message_counts: std::collections::HashMap::new(),
            loading_opencode: false,
            active_conversation: None,
            messages: Vec::new(),
            focused_message_idx: None,
            focused_code_block_idx: None,
            extracted_code_blocks: Vec::new(),
            chat_scroll_from_bottom: 0,
            streaming_turn_id: None,
            streaming_buffer: String::new(),
            streaming_reasoning: String::new(),
            composer: Composer::new(),
            modal: None,
            mcp_servers: Vec::new(),
            plugins: Vec::new(),
            integrations_tab: IntegrationsTab::McpServers,
            integrations_selected: 0,
            settings_category: SettingsCategory::General,
            settings_item_selected: 0,
            clipboard_diag,
            available_themes,
            anim: AnimationState {
                reduced_motion,
                ..AnimationState::default()
            },
            layout: UiLayoutAreas::default(),
            mouse_down_pos: None,
            toast: None,
            welcome_status: None,
        }
    }

    /// Single authoritative transition point for authentication state.
    /// Guarantees animation flags and screen gating stay synchronized.
    pub fn set_auth(&mut self, next: AuthFlowState) {
        self.anim.ops.authenticating = next.is_in_progress();
        if !next.is_authenticated() && self.screen == Screen::Main {
            self.screen = Screen::Welcome;
        }
        self.auth = next;
    }

    pub fn set_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.set_toast_secs(msg, is_error, 4);
    }

    pub fn set_toast_secs(&mut self, msg: impl Into<String>, is_error: bool, secs: u64) {
        self.toast = Some(Toast {
            message: msg.into(),
            is_error,
            expires_at: Instant::now() + std::time::Duration::from_secs(secs.max(1)),
        });
    }

    pub fn active_model_context_window(&self) -> Option<i64> {
        let model_id = self.selected_model.as_deref();
        if let Some(m) = model_id
            && let Some(found) = self.models.iter().find(|x| x.model == m || x.id == m)
            && found.context_window.is_some()
        {
            return found.context_window;
        }
        if let Some(def) = self.models.iter().find(|x| x.is_default)
            && def.context_window.is_some()
        {
            return def.context_window;
        }
        self.context_usage.max_context_tokens
    }

    pub fn refresh_context_estimate(&mut self) {
        let known_max = self.active_model_context_window();
        if self.context_usage.is_exact {
            self.context_usage.model_id = self.selected_model.clone();
            if known_max.is_some() {
                self.context_usage.max_context_tokens = known_max;
            }
            return;
        }
        self.context_usage = ContextUsageState::estimate_from_messages(
            self.selected_model.clone(),
            &self.messages,
            known_max,
        );
    }

    pub fn filtered_conversations(&self) -> Vec<&Conversation> {
        self.conversations
            .iter()
            .filter(|c| match self.sidebar_filter {
                SidebarFilter::Recents => !c.archived && c.source == ConversationSource::Native,
                SidebarFilter::Imported => {
                    c.source == ConversationSource::Imported
                        && !c.archived
                        && c.provider.as_deref() != Some("opencode")
                }
                SidebarFilter::OpenCode => false,
                SidebarFilter::Bookmarks => c.bookmarked && !c.archived,
                SidebarFilter::Archived => c.archived,
            })
            .collect()
    }

    pub fn filtered_opencode_sessions(&self) -> Vec<&crate::opencode::OpenCodeSession> {
        if self.sidebar_filter != SidebarFilter::OpenCode {
            return Vec::new();
        }
        self.opencode_sessions.iter().collect()
    }

    pub fn sidebar_item_count(&self) -> usize {
        if self.sidebar_filter == SidebarFilter::OpenCode {
            self.opencode_sessions.len()
        } else {
            self.filtered_conversations().len()
        }
    }

    pub fn filtered_palette(&self, query: &str) -> Vec<&'static PaletteCommand> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return PALETTE_COMMANDS.iter().collect();
        }
        PALETTE_COMMANDS
            .iter()
            .filter(|cmd| fuzzy_match(&cmd.label.to_lowercase(), &q))
            .collect()
    }

    pub fn set_activity(&mut self, next: AgentActivityState) {
        self.anim.ops.generating_response = next.is_active();
        self.activity = next;
    }

    pub fn slash_suggestions(&self) -> Vec<&'static SlashCommand> {
        filter_slash_commands(&self.composer.text())
    }

    pub fn active_account_profile(&self) -> Option<&AccountProfile> {
        self.accounts
            .iter()
            .find(|a| a.id == self.active_account_id)
            .or_else(|| self.accounts.iter().find(|a| a.is_active))
    }

    pub fn effective_model_display(&self) -> String {
        if let Some(m) = &self.selected_model {
            if let Some(found) = self.models.iter().find(|x| &x.model == m || &x.id == m) {
                return format!("{} ({})", found.display_name, found.model);
            }
            return m.clone();
        }
        if let Some(def) = self.models.iter().find(|x| x.is_default) {
            return format!("{} ({})", def.display_name, def.model);
        }
        "No model selected".to_string()
    }
}

pub fn fuzzy_match(haystack: &str, needle: &str) -> bool {
    if haystack.contains(needle) {
        return true;
    }
    let mut n_chars = needle.chars();
    let Some(mut target) = n_chars.next() else {
        return true;
    };
    for c in haystack.chars() {
        if c == target {
            if let Some(next) = n_chars.next() {
                target = next;
            } else {
                return true;
            }
        }
    }
    false
}
