use std::collections::HashMap;
use std::time::Instant;

use ratatui::layout::Rect;

use crate::clipboard::ClipboardDiagnostics;
use crate::config::{AmoledAccent, AppConfig};
use crate::domain::{
    AuthFlowState, CodeBlockEntry, ConnectionState, Conversation, Message, ModelInfo,
    PendingApproval, RateLimitInfo, SearchHit, UsageLimitNotice,
};
use crate::mcp::UnifiedMcpServer;
use crate::plugins::InstalledPluginState;
use crate::ui::anim::AnimationState;
use crate::ui::composer::Composer;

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
    Bookmarks,
    Archived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsCategory {
    Account,
    Models,
    Appearance,
    Conversations,
    Clipboard,
    Integrations,
    Security,
    General,
}

impl SettingsCategory {
    pub const ALL: &'static [SettingsCategory] = &[
        Self::Account,
        Self::Models,
        Self::Appearance,
        Self::Conversations,
        Self::Clipboard,
        Self::Integrations,
        Self::Security,
        Self::General,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Account => "Account",
            Self::Models => "Models",
            Self::Appearance => "Appearance",
            Self::Conversations => "Conversations",
            Self::Clipboard => "Clipboard",
            Self::Integrations => "Integrations",
            Self::Security => "Security",
            Self::General => "General",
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
    Approval(PendingApproval),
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
    Search,
    SelectModel,
    SelectTheme,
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
        label: "Copy Assistant Response (Plain Text)",
        shortcut: "y",
        action: PaletteAction::CopyResponse,
    },
    PaletteCommand {
        label: "Copy Assistant Response (Markdown)",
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
    OpenModels,
    OpenThemes,
    ToggleSidebar,
    ToggleAnimations,
    ToggleMouse,
    ImportArchive,
    OpenIntegrations,
    BackToMain,
}

#[derive(Debug, Clone, Default)]
pub struct UiLayoutAreas {
    pub top_bar_model: Option<Rect>,
    pub top_bar_account: Option<Rect>,
    pub top_bar_theme: Option<Rect>,

    pub welcome_browser_btn: Option<Rect>,
    pub welcome_device_btn: Option<Rect>,
    pub welcome_copy_url_btn: Option<Rect>,
    pub welcome_cancel_btn: Option<Rect>,

    pub sidebar_area: Option<Rect>,
    pub sidebar_new_chat_btn: Option<Rect>,
    pub sidebar_tabs: Vec<(SidebarFilter, Rect)>,
    pub sidebar_items: Vec<(usize, Rect)>,
    pub sidebar_nav_integrations: Option<Rect>,
    pub sidebar_nav_settings: Option<Rect>,
    pub sidebar_nav_help: Option<Rect>,

    pub chat_area: Option<Rect>,
    pub message_copy_plain: Vec<(usize, Rect)>,
    pub message_copy_md: Vec<(usize, Rect)>,
    pub code_block_copy: Vec<(usize, Rect)>,

    pub composer_area: Option<Rect>,
    pub composer_send_btn: Option<Rect>,

    pub modal_area: Option<Rect>,
    pub modal_items: Vec<(usize, Rect)>,
    pub modal_confirm_btn: Option<Rect>,
    pub modal_cancel_btn: Option<Rect>,

    pub settings_categories: Vec<(SettingsCategory, Rect)>,
    pub settings_accent_swatches: Vec<(AmoledAccent, Rect)>,
    pub settings_toggles: Vec<(SettingsToggle, Rect)>,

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

    pub conversations: Vec<Conversation>,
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
            conversations: Vec::new(),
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
            settings_category: SettingsCategory::Account,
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
        self.toast = Some(Toast {
            message: msg.into(),
            is_error,
            expires_at: Instant::now() + std::time::Duration::from_secs(4),
        });
    }

    pub fn filtered_conversations(&self) -> Vec<&Conversation> {
        use crate::domain::ConversationSource;
        self.conversations
            .iter()
            .filter(|c| match self.sidebar_filter {
                SidebarFilter::Recents => c.source == ConversationSource::Native && !c.archived,
                SidebarFilter::Imported => c.source == ConversationSource::Imported && !c.archived,
                SidebarFilter::Bookmarks => c.bookmarked && !c.archived,
                SidebarFilter::Archived => c.archived,
            })
            .collect()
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
