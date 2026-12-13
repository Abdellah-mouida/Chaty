use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event as TermEvent, EventStream, KeyCode, KeyEvent,
    KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use futures::StreamExt;
use tokio::sync::mpsc;

use crate::clipboard::ClipboardService;
use crate::codex::{
    CodexClient, CodexEvent, LoginStartResult, McpServerRuntimeStatus, find_codex_executable,
    parse_thread_item_to_message,
};
use crate::config::{AmoledAccent, AppConfig};
use crate::domain::{
    ApprovalChoice, ApprovalKind, AuthFlowState, AuthStatus, ConnectionState, Conversation,
    ConversationSource, Message, MessageRole, ModelInfo, RateLimitInfo, UsageLimitNotice,
};
use crate::errors::{ChatyError, Result};
use crate::history::{ImportLimits, build_continuation_context, parse_chatgpt_export_zip};
use crate::markdown::markdown_to_plain_text;
use crate::mcp::{
    LocalMcpServerConfig, McpConfigFile, McpTransportConfig, ServerApprovalMode, merge_mcp_view,
};
use crate::plugins::PluginRegistry;
use crate::security::{AppPaths, open_url_in_browser, validate_https_url};
use crate::storage::Storage;
use crate::theme::{ThemeManager, detect_color_depth};
use crate::ui::state::{SettingsToggle, rect_contains};
use crate::ui::{
    IntegrationsTab, MainFocus, Modal, PaletteAction, Screen, SettingsCategory, SidebarFilter,
    UiState, render_app,
};

#[derive(Debug)]
pub enum InternalAction {
    RuntimeConnected {
        client: Arc<CodexClient>,
        codex_home: String,
        user_agent: String,
        rx: mpsc::UnboundedReceiver<CodexEvent>,
    },
    RuntimeFailed(String),
    LoginStarted(std::result::Result<LoginStartResult, String>),
    BrowserOpened {
        login_id: String,
        auth_url: String,
        opened: bool,
        error: Option<String>,
    },
    AccountVerified(std::result::Result<AuthStatus, String>),
    ModelsLoaded(std::result::Result<Vec<ModelInfo>, String>),
    RateLimitsLoaded(Option<RateLimitInfo>),
    ThreadsLoaded(Vec<Conversation>),
    McpListLoaded(Vec<McpServerRuntimeStatus>),
}

struct TerminalRestoreGuard {
    mouse_enabled: bool,
}

impl Drop for TerminalRestoreGuard {
    fn drop(&mut self) {
        if self.mouse_enabled {
            let _ = execute!(std::io::stdout(), DisableMouseCapture);
        }
        let _ = execute!(std::io::stdout(), DisableFocusChange, DisableBracketedPaste);
        ratatui::restore();
    }
}

pub struct AppRuntime {
    pub paths: AppPaths,
    pub storage: Storage,
    pub theme_mgr: ThemeManager,
    pub clipboard: ClipboardService,
    pub mcp_cfg: McpConfigFile,
    pub plugins: PluginRegistry,
    pub codex: Option<Arc<CodexClient>>,
    pub runtime_mcp: Vec<McpServerRuntimeStatus>,
    pub state: UiState,
    pub active_login_id: Option<String>,
    pub should_quit: bool,
    action_tx: mpsc::UnboundedSender<InternalAction>,
    action_rx: mpsc::UnboundedReceiver<InternalAction>,
    codex_rx: Option<mpsc::UnboundedReceiver<CodexEvent>>,
    auth_poll_inflight: bool,
    last_auth_poll: Instant,
    mouse_captured: bool,
}

impl AppRuntime {
    pub fn bootstrap(paths: AppPaths) -> Result<Self> {
        paths.ensure_dirs()?;
        ThemeManager::seed_missing_builtins(&paths.themes_dir)?;

        let config = AppConfig::load_or_default(&paths.config_file)?;
        let theme_mgr = ThemeManager::load(&paths.themes_dir);
        let clipboard =
            ClipboardService::new(config.clipboard.provider, config.clipboard.osc52_fallback);
        let mcp_cfg = McpConfigFile::load_or_default(&paths.mcp_file)?;
        let plugins = PluginRegistry::load_or_init(&paths.plugins_file)?;
        let storage = Storage::open(&paths.db_file)?;
        let conversations = storage.list_conversations(None, true, false, 200, 0)?;

        let mut state = UiState::new(config, clipboard.diagnostics(), theme_mgr.list());
        state.conversations = conversations;
        state.mcp_servers = merge_mcp_view(&mcp_cfg, &[]);
        state.plugins = plugins.state.plugins.values().cloned().collect();

        let (action_tx, action_rx) = mpsc::unbounded_channel();

        Ok(Self {
            paths,
            storage,
            theme_mgr,
            clipboard,
            mcp_cfg,
            plugins,
            codex: None,
            runtime_mcp: Vec::new(),
            state,
            active_login_id: None,
            should_quit: false,
            action_tx,
            action_rx,
            codex_rx: None,
            auth_poll_inflight: false,
            last_auth_poll: Instant::now(),
            mouse_captured: false,
        })
    }

    #[doc(hidden)]
    pub fn attach_client_for_test(
        &mut self,
        client: Arc<CodexClient>,
        rx: mpsc::UnboundedReceiver<CodexEvent>,
        codex_home: &str,
        user_agent: &str,
    ) {
        self.state.connection = ConnectionState::Connected {
            codex_home: codex_home.into(),
            user_agent: user_agent.into(),
        };
        self.codex = Some(client);
        self.codex_rx = Some(rx);
    }

    #[doc(hidden)]
    pub async fn pump_events_for_test(&mut self, timeout_ms: u64) {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            while let Ok(act) = self.action_rx.try_recv() {
                self.apply_internal_action(act).await;
            }
            let mut drained_codex = Vec::new();
            if let Some(rx) = &mut self.codex_rx {
                while let Ok(ev) = rx.try_recv() {
                    drained_codex.push(ev);
                }
            }
            for ev in drained_codex {
                self.handle_codex_event(ev).await;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::select! {
                Some(act) = self.action_rx.recv() => {
                    self.apply_internal_action(act).await;
                }
                Some(ev) = async {
                    match &mut self.codex_rx {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending::<Option<CodexEvent>>().await,
                    }
                } => {
                    self.handle_codex_event(ev).await;
                }
                _ = tokio::time::sleep_until(deadline) => {
                    break;
                }
            }
        }
    }

    pub fn spawn_connect_runtime(&mut self) {
        self.state.connection = ConnectionState::Starting;
        self.state.anim.ops.initializing_runtime = true;
        self.state.set_auth(AuthFlowState::RefreshingSession);

        let tx = self.action_tx.clone();
        tokio::spawn(async move {
            let Some(codex_bin) = find_codex_executable() else {
                let _ = tx.send(InternalAction::RuntimeFailed(
                    "Codex CLI not found in PATH. Install @openai/codex to connect ChatGPT.".into(),
                ));
                return;
            };
            match CodexClient::spawn_official(&codex_bin, &[]).await {
                Ok((client, rx)) => match client.initialize().await {
                    Ok(init) => {
                        let _ = tx.send(InternalAction::RuntimeConnected {
                            client,
                            codex_home: init.codex_home,
                            user_agent: init.user_agent,
                            rx,
                        });
                    }
                    Err(e) => {
                        client.shutdown().await;
                        let _ = tx.send(InternalAction::RuntimeFailed(format!(
                            "Protocol initialization failed: {e}"
                        )));
                    }
                },
                Err(e) => {
                    let _ = tx.send(InternalAction::RuntimeFailed(e.to_string()));
                }
            }
        });
    }

    fn spawn_verify_account(&mut self, refresh_token: bool) {
        let Some(client) = self.codex.clone() else {
            return;
        };
        if self.auth_poll_inflight {
            return;
        }
        self.auth_poll_inflight = true;
        let tx = self.action_tx.clone();
        tokio::spawn(async move {
            let res = client
                .account_read(refresh_token)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(InternalAction::AccountVerified(res));
        });
    }

    fn spawn_hydrate_session(&mut self) {
        let Some(client) = self.codex.clone() else {
            return;
        };
        self.state.anim.ops.loading_models = true;
        self.state.anim.ops.loading_history = true;
        self.state.anim.ops.mcp_connecting = true;

        let tx = self.action_tx.clone();
        let c1 = Arc::clone(&client);
        tokio::spawn(async move {
            let res = c1.model_list().await.map_err(|e| e.to_string());
            let _ = tx.send(InternalAction::ModelsLoaded(res));
        });

        let tx = self.action_tx.clone();
        let c2 = Arc::clone(&client);
        tokio::spawn(async move {
            let rl = c2.rate_limits_read().await.ok().flatten();
            let _ = tx.send(InternalAction::RateLimitsLoaded(rl));
        });

        let tx = self.action_tx.clone();
        let c3 = Arc::clone(&client);
        tokio::spawn(async move {
            let threads = c3.thread_list(false, None, 50).await.unwrap_or_default();
            let _ = tx.send(InternalAction::ThreadsLoaded(threads));
        });

        let tx = self.action_tx.clone();
        tokio::spawn(async move {
            let list = client.mcp_server_status_list().await.unwrap_or_default();
            let _ = tx.send(InternalAction::McpListLoaded(list));
        });
    }

    pub async fn run_tui(mut self) -> Result<()> {
        let mut terminal = ratatui::init();
        self.mouse_captured = self.state.config.appearance.mouse_enabled;
        let mut guard = TerminalRestoreGuard {
            mouse_enabled: self.mouse_captured,
        };
        let _ = execute!(std::io::stdout(), EnableBracketedPaste, EnableFocusChange);
        if self.mouse_captured {
            let _ = execute!(std::io::stdout(), EnableMouseCapture);
        }

        self.spawn_connect_runtime();
        let mut term_events = EventStream::new();
        let mut tick = tokio::time::interval(Duration::from_millis(90));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut needs_redraw = true;

        let res = loop {
            if let Some(toast) = &self.state.toast
                && Instant::now() >= toast.expires_at
            {
                self.state.toast = None;
                needs_redraw = true;
            }

            if needs_redraw {
                let depth = detect_color_depth(self.state.config.appearance.color_mode);
                let theme = self.theme_mgr.resolve_with_accent(
                    &self.state.config.theme,
                    self.state.config.appearance.amoled_accent,
                    self.state.config.appearance.color_mode,
                );

                if let Err(e) = terminal.draw(|f| render_app(f, &mut self.state, &theme, depth)) {
                    break Err(e.into());
                }
                needs_redraw = false;
            }

            if self.should_quit {
                break Ok(());
            }

            tokio::select! {
                maybe_term = term_events.next() => {
                    match maybe_term {
                        Some(Ok(ev)) => {
                            self.handle_terminal_event(ev).await;
                            needs_redraw = true;
                        }
                        Some(Err(_)) | None => break Ok(()),
                    }
                }
                Some(act) = self.action_rx.recv() => {
                    self.apply_internal_action(act).await;
                    needs_redraw = true;
                }
                Some(ev) = async {
                    match &mut self.codex_rx {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending::<Option<CodexEvent>>().await,
                    }
                } => {
                    self.handle_codex_event(ev).await;
                    needs_redraw = true;
                }
                _ = tick.tick() => {
                    if self.state.anim.tick() {
                        needs_redraw = true;
                    }
                    if matches!(
                        self.state.auth,
                        AuthFlowState::WaitingForBrowser { .. }
                            | AuthFlowState::WaitingForDeviceCode { .. }
                    ) && self.last_auth_poll.elapsed() >= Duration::from_secs(2)
                        && !self.auth_poll_inflight
                    {
                        self.last_auth_poll = Instant::now();
                        self.spawn_verify_account(false);
                    }
                }
            }
            guard.mouse_enabled = self.mouse_captured;
        };

        if let Some(client) = self.codex.take() {
            client.shutdown().await;
        }
        drop(guard);
        res
    }

    pub async fn apply_internal_action(&mut self, act: InternalAction) {
        match act {
            InternalAction::RuntimeConnected {
                client,
                codex_home,
                user_agent,
                rx,
            } => {
                self.state.anim.ops.initializing_runtime = false;
                self.state.connection = ConnectionState::Connected {
                    codex_home,
                    user_agent,
                };
                self.codex = Some(client);
                self.codex_rx = Some(rx);
                self.spawn_verify_account(false);
            }
            InternalAction::RuntimeFailed(msg) => {
                self.state.anim.ops.clear_all();
                self.state.connection = ConnectionState::Error(msg.clone());
                self.state.set_auth(AuthFlowState::RuntimeUnavailable(msg));
            }
            InternalAction::LoginStarted(Ok(LoginStartResult::Browser { login_id, auth_url })) => {
                if validate_https_url(&auth_url, true).is_err() {
                    self.state.set_auth(AuthFlowState::AuthenticationError(
                        "Blocked untrusted non-HTTPS authorization URL.".into(),
                    ));
                    return;
                }
                self.active_login_id = Some(login_id.clone());
                self.last_auth_poll = Instant::now();
                self.state.set_auth(AuthFlowState::WaitingForBrowser {
                    login_id: login_id.clone(),
                    auth_url: auth_url.clone(),
                    browser_opened: false,
                    browser_open_error: None,
                });

                let tx = self.action_tx.clone();
                let url_for_browser = auth_url.clone();
                tokio::task::spawn_blocking(move || {
                    let res = open_url_in_browser(&url_for_browser);
                    let _ = tx.send(InternalAction::BrowserOpened {
                        login_id,
                        auth_url: url_for_browser,
                        opened: res.is_ok(),
                        error: res.err().map(|e| e.to_string()),
                    });
                });
            }
            InternalAction::LoginStarted(Ok(LoginStartResult::DeviceCode {
                login_id,
                verification_url,
                user_code,
            })) => {
                self.active_login_id = Some(login_id.clone());
                self.last_auth_poll = Instant::now();
                self.state.set_auth(AuthFlowState::WaitingForDeviceCode {
                    login_id,
                    verification_url,
                    user_code,
                });
            }
            InternalAction::LoginStarted(Err(err)) => {
                self.active_login_id = None;
                self.state.set_auth(AuthFlowState::AuthenticationError(err));
            }
            InternalAction::BrowserOpened {
                login_id,
                auth_url,
                opened,
                error,
            } => {
                if self.state.auth.active_login_id() == Some(login_id.as_str()) {
                    self.state.set_auth(AuthFlowState::WaitingForBrowser {
                        login_id,
                        auth_url,
                        browser_opened: opened,
                        browser_open_error: error,
                    });
                }
            }
            InternalAction::AccountVerified(Ok(status)) => {
                self.auth_poll_inflight = false;
                match status {
                    AuthStatus::Authenticated {
                        email,
                        plan_type,
                        workspace_name,
                    } => {
                        let was_authed = self.state.auth.is_authenticated();
                        self.active_login_id = None;
                        if matches!(self.state.modal, Some(Modal::DeviceCodeAuth { .. })) {
                            self.state.modal = None;
                        }
                        self.state.welcome_status = None;
                        self.state.set_auth(AuthFlowState::Authenticated {
                            email,
                            plan_type,
                            workspace_name,
                        });
                        if self.state.screen == Screen::Welcome {
                            self.state.screen = Screen::Main;
                        }
                        if !was_authed || self.state.models.is_empty() {
                            self.spawn_hydrate_session();
                        }
                        if !was_authed {
                            self.state.set_toast("Signed in with ChatGPT", false);
                        }
                    }
                    AuthStatus::Unauthenticated => {
                        // Do not clear WaitingForBrowser / WaitingForDeviceCode during background poll!
                        if !matches!(
                            self.state.auth,
                            AuthFlowState::StartingLogin
                                | AuthFlowState::WaitingForBrowser { .. }
                                | AuthFlowState::WaitingForDeviceCode { .. }
                        ) {
                            if matches!(self.state.auth, AuthFlowState::VerifyingAuthentication) {
                                self.state.set_auth(AuthFlowState::AuthenticationError(
                                    "Browser sign-in did not verify an active ChatGPT session."
                                        .into(),
                                ));
                            } else {
                                self.state.set_auth(AuthFlowState::Unauthenticated);
                            }
                        }
                    }
                    AuthStatus::ApiKeyBlocked => {
                        self.state.set_auth(AuthFlowState::ApiKeyBlocked);
                    }
                    AuthStatus::Expired(msg) => {
                        self.state
                            .set_auth(AuthFlowState::AuthenticationExpired(msg));
                    }
                    AuthStatus::RuntimeUnavailable(msg) => {
                        self.state.set_auth(AuthFlowState::RuntimeUnavailable(msg));
                    }
                    AuthStatus::Unknown => {}
                }
            }
            InternalAction::AccountVerified(Err(err)) => {
                self.auth_poll_inflight = false;
                if !matches!(
                    self.state.auth,
                    AuthFlowState::WaitingForBrowser { .. }
                        | AuthFlowState::WaitingForDeviceCode { .. }
                ) {
                    self.state
                        .set_auth(AuthFlowState::AuthenticationExpired(err));
                }
            }
            InternalAction::ModelsLoaded(Ok(models)) => {
                self.state.anim.ops.loading_models = false;
                self.state.model_load_error = None;
                let visible: Vec<_> = models.into_iter().filter(|m| !m.hidden).collect();
                if self.state.selected_model.is_none()
                    && let Some(def) = visible.iter().find(|m| m.is_default).or(visible.first())
                {
                    self.state.selected_model = Some(def.model.clone());
                }
                self.state.models = visible;
            }
            InternalAction::ModelsLoaded(Err(err)) => {
                self.state.anim.ops.loading_models = false;
                // Preserve Authenticated state; report model error separately.
                self.state.model_load_error = Some(err.clone());
                self.state
                    .set_toast(format!("Model loading error: {err}"), true);
            }
            InternalAction::RateLimitsLoaded(rl) => {
                self.state.rate_limits = rl;
            }
            InternalAction::ThreadsLoaded(threads) => {
                self.state.anim.ops.loading_history = false;
                for t in threads {
                    let _ = self.storage.upsert_conversation(&t);
                }
                self.reload_conversations_from_db();
            }
            InternalAction::McpListLoaded(list) => {
                self.state.anim.ops.mcp_connecting = false;
                self.runtime_mcp = list;
                self.state.mcp_servers = merge_mcp_view(&self.mcp_cfg, &self.runtime_mcp);
            }
        }
    }

    pub async fn handle_terminal_event(&mut self, ev: TermEvent) {
        match ev {
            TermEvent::FocusGained => {
                self.state.anim.terminal_focused = true;
            }
            TermEvent::FocusLost => {
                self.state.anim.terminal_focused = false;
            }
            TermEvent::Paste(text) => {
                if let Some(modal) = &mut self.state.modal {
                    match modal {
                        Modal::ImportArchive { path_input, .. } => path_input.push_str(&text),
                        Modal::CommandPalette { query, .. } => query.push_str(&text),
                        Modal::Search { query, .. } => query.push_str(&text),
                        Modal::RenameConversation { title_input, .. } => {
                            title_input.push_str(&text)
                        }
                        _ => {}
                    }
                } else if self.state.screen == Screen::Main
                    && self.state.focus == MainFocus::Composer
                    && self.state.auth.is_authenticated()
                {
                    self.state.composer.insert_str(&text);
                }
            }
            TermEvent::Key(key) if key.kind == KeyEventKind::Press => {
                self.handle_key(key).await;
            }
            TermEvent::Mouse(mouse) => {
                self.handle_mouse(mouse).await;
            }
            _ => {}
        }
    }

    pub async fn handle_mouse(&mut self, mouse: MouseEvent) {
        if !self.state.config.appearance.mouse_enabled {
            return;
        }
        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.state.mouse_down_pos = Some((col, row));
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let down = self.state.mouse_down_pos.take();
                // Require press+release on same cell so terminal text drag-selection never triggers clicks.
                if down == Some((col, row)) {
                    self.handle_left_click(col, row).await;
                }
            }
            MouseEventKind::ScrollUp => self.handle_scroll(col, row, true),
            MouseEventKind::ScrollDown => self.handle_scroll(col, row, false),
            _ => {}
        }
    }

    fn handle_scroll(&mut self, col: u16, row: u16, up: bool) {
        if let Some(modal) = &mut self.state.modal {
            match modal {
                Modal::CommandPalette { selected, .. }
                | Modal::ModelSelector { selected }
                | Modal::ThemeSelector { selected } => {
                    if up {
                        *selected = selected.saturating_sub(1);
                    } else {
                        *selected = selected.saturating_add(1);
                    }
                }
                Modal::Search { hits, selected, .. } => {
                    if up {
                        *selected = selected.saturating_sub(1);
                    } else if *selected + 1 < hits.len() {
                        *selected += 1;
                    }
                }
                Modal::ContinueImport {
                    messages, cursor, ..
                } => {
                    if up {
                        *cursor = cursor.saturating_sub(1);
                    } else if *cursor + 1 < messages.len() {
                        *cursor += 1;
                    }
                }
                _ => {}
            }
            return;
        }

        match self.state.screen {
            Screen::Main => {
                if self
                    .state
                    .layout
                    .sidebar_area
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    let len = self.state.filtered_conversations().len();
                    if up {
                        self.state.sidebar_selected = self.state.sidebar_selected.saturating_sub(1);
                    } else if self.state.sidebar_selected + 1 < len {
                        self.state.sidebar_selected += 1;
                    }
                } else if up {
                    self.state.chat_scroll_from_bottom =
                        self.state.chat_scroll_from_bottom.saturating_add(3);
                } else {
                    self.state.chat_scroll_from_bottom =
                        self.state.chat_scroll_from_bottom.saturating_sub(3);
                }
            }
            Screen::Integrations => {
                let len = match self.state.integrations_tab {
                    IntegrationsTab::McpServers => self.state.mcp_servers.len(),
                    IntegrationsTab::Plugins => self.state.plugins.len(),
                };
                if up {
                    self.state.integrations_selected =
                        self.state.integrations_selected.saturating_sub(1);
                } else if self.state.integrations_selected + 1 < len {
                    self.state.integrations_selected += 1;
                }
            }
            Screen::Settings => {
                let all = SettingsCategory::ALL;
                let idx = all
                    .iter()
                    .position(|c| *c == self.state.settings_category)
                    .unwrap_or(0);
                if up {
                    self.state.settings_category = all[idx.saturating_sub(1)];
                } else {
                    self.state.settings_category = all[(idx + 1).min(all.len() - 1)];
                }
            }
            _ => {}
        }
    }

    async fn handle_left_click(&mut self, col: u16, row: u16) {
        if self.state.modal.is_some() {
            self.handle_modal_click(col, row).await;
            return;
        }

        match self.state.screen {
            Screen::Welcome => {
                if self
                    .state
                    .layout
                    .welcome_browser_btn
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.start_browser_login();
                } else if self
                    .state
                    .layout
                    .welcome_device_btn
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.start_device_code_login();
                } else if self
                    .state
                    .layout
                    .welcome_copy_url_btn
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.copy_active_auth_url();
                } else if self
                    .state
                    .layout
                    .welcome_cancel_btn
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.cancel_active_login();
                }
            }
            Screen::Main => {
                if self
                    .state
                    .layout
                    .top_bar_model
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.modal = Some(Modal::ModelSelector { selected: 0 });
                    return;
                }
                if self
                    .state
                    .layout
                    .top_bar_account
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.settings_category = SettingsCategory::Account;
                    self.state.screen = Screen::Settings;
                    return;
                }
                if self
                    .state
                    .layout
                    .sidebar_new_chat_btn
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.new_chat().await;
                    return;
                }
                for (filter, rect) in self.state.layout.sidebar_tabs.clone() {
                    if rect_contains(rect, col, row) {
                        self.state.sidebar_filter = filter;
                        self.state.sidebar_selected = 0;
                        self.state.focus = MainFocus::Sidebar;
                        return;
                    }
                }
                for (idx, rect) in self.state.layout.sidebar_items.clone() {
                    if rect_contains(rect, col, row) {
                        self.state.sidebar_selected = idx;
                        if let Some(conv) = self
                            .state
                            .filtered_conversations()
                            .get(idx)
                            .map(|c| (*c).clone())
                        {
                            self.open_conversation(conv).await;
                            self.state.focus = MainFocus::Composer;
                        }
                        return;
                    }
                }
                if self
                    .state
                    .layout
                    .sidebar_nav_integrations
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.screen = Screen::Integrations;
                    return;
                }
                if self
                    .state
                    .layout
                    .sidebar_nav_settings
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.screen = Screen::Settings;
                    return;
                }
                if self
                    .state
                    .layout
                    .sidebar_nav_help
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.screen = Screen::Help;
                    return;
                }
                for (msg_idx, rect) in self.state.layout.message_copy_plain.clone() {
                    if rect_contains(rect, col, row) {
                        self.state.focused_message_idx = Some(msg_idx);
                        self.copy_message_idx(msg_idx, false);
                        return;
                    }
                }
                for (msg_idx, rect) in self.state.layout.message_copy_md.clone() {
                    if rect_contains(rect, col, row) {
                        self.state.focused_message_idx = Some(msg_idx);
                        self.copy_message_idx(msg_idx, true);
                        return;
                    }
                }
                for (b_idx, rect) in self.state.layout.code_block_copy.clone() {
                    if rect_contains(rect, col, row) {
                        self.state.focused_code_block_idx = Some(b_idx);
                        self.copy_code_block_idx(b_idx);
                        return;
                    }
                }
                if self
                    .state
                    .layout
                    .composer_send_btn
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    if let Some(text) = self.state.composer.submit() {
                        self.send_user_message(text).await;
                    }
                    return;
                }
                if self
                    .state
                    .layout
                    .composer_area
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.focus = MainFocus::Composer;
                    return;
                }
                if self
                    .state
                    .layout
                    .chat_area
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.focus = MainFocus::Messages;
                    return;
                }
                if self
                    .state
                    .layout
                    .sidebar_area
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.focus = MainFocus::Sidebar;
                }
            }
            Screen::Settings => {
                for (cat, rect) in self.state.layout.settings_categories.clone() {
                    if rect_contains(rect, col, row) {
                        self.state.settings_category = cat;
                        return;
                    }
                }
                for (acc, rect) in self.state.layout.settings_accent_swatches.clone() {
                    if rect_contains(rect, col, row) {
                        self.set_amoled_accent(acc);
                        return;
                    }
                }
                for (toggle, rect) in self.state.layout.settings_toggles.clone() {
                    if rect_contains(rect, col, row) {
                        self.execute_settings_toggle(toggle).await;
                        return;
                    }
                }
            }
            Screen::Integrations => {
                for (tab, rect) in self.state.layout.integrations_tabs.clone() {
                    if rect_contains(rect, col, row) {
                        self.state.integrations_tab = tab;
                        self.state.integrations_selected = 0;
                        return;
                    }
                }
                for (idx, rect) in self.state.layout.integrations_items.clone() {
                    if rect_contains(rect, col, row) {
                        self.state.integrations_selected = idx;
                        return;
                    }
                }
                if self
                    .state
                    .layout
                    .integrations_back_btn
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.screen = if self.state.auth.is_authenticated() {
                        Screen::Main
                    } else {
                        Screen::Welcome
                    };
                }
            }
            Screen::Help => {
                if self
                    .state
                    .layout
                    .help_back_btn
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.screen = if self.state.auth.is_authenticated() {
                        Screen::Main
                    } else {
                        Screen::Welcome
                    };
                }
            }
        }
    }

    async fn handle_modal_click(&mut self, col: u16, row: u16) {
        if let Some(area) = self.state.layout.modal_area
            && !rect_contains(area, col, row)
        {
            // Click outside non-blocking dialog closes it cleanly.
            if !matches!(self.state.modal, Some(Modal::Approval(_))) {
                self.state.modal = None;
            }
            return;
        }

        if self
            .state
            .layout
            .modal_cancel_btn
            .is_some_and(|r| rect_contains(r, col, row))
        {
            if let Some(Modal::Approval(req)) = self.state.modal.take()
                && let Some(client) = &self.codex
            {
                let _ = client
                    .respond_approval(req.rpc_id, &req.kind, ApprovalChoice::Decline)
                    .await;
            } else {
                self.state.modal = None;
            }
            return;
        }

        if self
            .state
            .layout
            .modal_confirm_btn
            .is_some_and(|r| rect_contains(r, col, row))
        {
            match self.state.modal.take() {
                Some(Modal::Approval(req)) => {
                    if let Some(client) = &self.codex {
                        let _ = client
                            .respond_approval(req.rpc_id, &req.kind, ApprovalChoice::AcceptOnce)
                            .await;
                    }
                }
                Some(Modal::ContinueImport {
                    source_conv_id,
                    source_title,
                    messages,
                    selected_map,
                    ..
                }) => {
                    let chosen: Vec<Message> = messages
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *selected_map.get(i).unwrap_or(&true))
                        .map(|(_, m)| m.clone())
                        .collect();
                    if chosen.is_empty() {
                        self.state
                            .set_toast("Select at least one message to continue", true);
                    } else {
                        let ctx = build_continuation_context(&source_title, &chosen, 16_000);
                        self.continue_in_new_thread(&source_conv_id, &source_title, ctx)
                            .await;
                    }
                }
                other => self.state.modal = other,
            }
            return;
        }

        for (idx, rect) in self.state.layout.modal_items.clone() {
            if rect_contains(rect, col, row) {
                let Some(modal) = self.state.modal.take() else {
                    return;
                };
                match modal {
                    Modal::CommandPalette { query, .. } => {
                        let cmds = self.state.filtered_palette(&query);
                        if let Some(cmd) = cmds.get(idx) {
                            self.execute_palette_action(cmd.action).await;
                        }
                    }
                    Modal::ModelSelector { .. } => {
                        if let Some(m) = self.state.models.get(idx).cloned() {
                            self.state.selected_model = Some(m.model.clone());
                            self.state.config.selected_model = Some(m.model.clone());
                            let _ = self.state.config.save(&self.paths.config_file);
                            self.state.usage_limit_notice = None;
                            self.state
                                .set_toast(format!("Selected model {}", m.display_name), false);
                        }
                    }
                    Modal::ThemeSelector { .. } => {
                        if let Some((id, name)) = self.state.available_themes.get(idx).cloned() {
                            self.state.config.theme = id;
                            let _ = self.state.config.save(&self.paths.config_file);
                            self.state.set_toast(format!("Theme: {name}"), false);
                        }
                    }
                    Modal::Search { hits, .. } => {
                        if let Some(hit) = hits.get(idx)
                            && let Ok(Some(conv)) =
                                self.storage.get_conversation(&hit.conversation_id)
                        {
                            self.open_conversation(conv).await;
                        }
                    }
                    Modal::ContinueImport {
                        source_conv_id,
                        source_title,
                        messages,
                        mut selected_map,
                        ..
                    } => {
                        let cur_val = *selected_map.get(&idx).unwrap_or(&true);
                        selected_map.insert(idx, !cur_val);
                        let preview_text = rebuild_preview(&source_title, &messages, &selected_map);
                        self.state.modal = Some(Modal::ContinueImport {
                            source_conv_id,
                            source_title,
                            messages,
                            selected_map,
                            cursor: idx,
                            preview_text,
                        });
                    }
                    other => self.state.modal = Some(other),
                }
                return;
            }
        }
    }

    async fn execute_settings_toggle(&mut self, toggle: SettingsToggle) {
        match toggle {
            SettingsToggle::SignInBrowser => {
                self.state.screen = Screen::Welcome;
                self.start_browser_login();
            }
            SettingsToggle::SignInDevice => {
                self.state.screen = Screen::Welcome;
                self.start_device_code_login();
            }
            SettingsToggle::SignOut => self.logout().await,
            SettingsToggle::OpenModels => {
                self.state.modal = Some(Modal::ModelSelector { selected: 0 });
            }
            SettingsToggle::OpenThemes => {
                self.state.modal = Some(Modal::ThemeSelector { selected: 0 });
            }
            SettingsToggle::ToggleSidebar => {
                self.state.sidebar_visible = !self.state.sidebar_visible;
                self.state.config.appearance.show_sidebar = self.state.sidebar_visible;
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::ToggleAnimations => {
                self.state.config.appearance.animations = !self.state.config.appearance.animations;
                self.state.anim.reduced_motion = !self.state.config.appearance.animations;
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::ToggleMouse => {
                self.state.config.appearance.mouse_enabled =
                    !self.state.config.appearance.mouse_enabled;
                self.mouse_captured = self.state.config.appearance.mouse_enabled;
                if self.mouse_captured {
                    let _ = execute!(std::io::stdout(), EnableMouseCapture);
                } else {
                    let _ = execute!(std::io::stdout(), DisableMouseCapture);
                }
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::ImportArchive => {
                self.state.modal = Some(Modal::ImportArchive {
                    path_input: String::new(),
                    error: None,
                });
            }
            SettingsToggle::OpenIntegrations => {
                self.state.screen = Screen::Integrations;
            }
            SettingsToggle::BackToMain => {
                self.state.screen = if self.state.auth.is_authenticated() {
                    Screen::Main
                } else {
                    Screen::Welcome
                };
            }
        }
    }

    pub fn set_amoled_accent(&mut self, accent: AmoledAccent) {
        self.state.config.appearance.amoled_accent = accent;
        let _ = self.state.config.save(&self.paths.config_file);
        self.state
            .set_toast(format!("AMOLED accent: {}", accent.label()), false);
    }

    pub async fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('q') {
            self.should_quit = true;
            return;
        }

        if self.state.modal.is_some() {
            self.handle_modal_key(key).await;
            return;
        }

        // Enforce mandatory authentication before entering the main chat interface.
        if !self.state.auth.is_authenticated() && self.state.screen == Screen::Main {
            self.state.screen = Screen::Welcome;
        }

        match self.state.screen {
            Screen::Welcome => self.handle_welcome_key(key).await,
            Screen::Integrations => self.handle_integrations_key(key).await,
            Screen::Settings => self.handle_settings_key(key).await,
            Screen::Help => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                    self.state.screen = if self.state.auth.is_authenticated() {
                        Screen::Main
                    } else {
                        Screen::Welcome
                    };
                }
            }
            Screen::Main => self.handle_main_key(key).await,
        }
    }

    async fn handle_welcome_key(&mut self, key: KeyEvent) {
        if self.state.auth.is_in_progress() {
            match key.code {
                KeyCode::Esc => self.cancel_active_login(),
                KeyCode::Char('c') | KeyCode::Char('C') => self.copy_active_auth_url(),
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Enter | KeyCode::Char('1') => self.start_browser_login(),
            KeyCode::Char('2') => self.start_device_code_login(),
            _ => {}
        }
    }

    async fn handle_main_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        if ctrl {
            match key.code {
                KeyCode::Char('k') => {
                    self.state.modal = Some(Modal::CommandPalette {
                        query: String::new(),
                        selected: 0,
                    });
                    return;
                }
                KeyCode::Char('n') => {
                    self.new_chat().await;
                    return;
                }
                KeyCode::Char('p') => {
                    self.state.modal = Some(Modal::Search {
                        query: String::new(),
                        hits: Vec::new(),
                        selected: 0,
                    });
                    return;
                }
                KeyCode::Char('b') => {
                    self.state.sidebar_visible = !self.state.sidebar_visible;
                    self.state.config.appearance.show_sidebar = self.state.sidebar_visible;
                    let _ = self.state.config.save(&self.paths.config_file);
                    return;
                }
                KeyCode::Char('t') => {
                    self.state.modal = Some(Modal::ThemeSelector { selected: 0 });
                    return;
                }
                KeyCode::Char('m') => {
                    self.state.modal = Some(Modal::ModelSelector { selected: 0 });
                    return;
                }
                KeyCode::Char(',') => {
                    self.state.screen = Screen::Settings;
                    return;
                }
                KeyCode::Char('l') => {
                    self.state.composer.clear();
                    return;
                }
                KeyCode::Char('C') | KeyCode::Char('c') if shift => {
                    self.copy_focused_or_latest(true);
                    return;
                }
                _ => {}
            }
        }

        if key.code == KeyCode::F(1) {
            self.state.screen = Screen::Help;
            return;
        }

        if key.code == KeyCode::Esc {
            if let Some(turn_id) = self.state.streaming_turn_id.clone() {
                if let (Some(client), Some(conv)) =
                    (self.codex.as_ref(), self.state.active_conversation.as_ref())
                {
                    let _ = client.turn_interrupt(&conv.id, &turn_id).await;
                    self.state.set_toast("Interrupting response...", false);
                }
            } else if self.state.focus != MainFocus::Composer {
                self.state.focus = MainFocus::Composer;
            }
            return;
        }

        if key.code == KeyCode::Tab {
            self.state.focus = match self.state.focus {
                MainFocus::Composer => {
                    if self.state.sidebar_visible {
                        MainFocus::Sidebar
                    } else {
                        MainFocus::Messages
                    }
                }
                MainFocus::Sidebar => MainFocus::Messages,
                MainFocus::Messages => MainFocus::Composer,
            };
            if self.state.focus == MainFocus::Messages
                && self.state.focused_message_idx.is_none()
                && !self.state.messages.is_empty()
            {
                self.state.focused_message_idx = Some(self.state.messages.len() - 1);
            }
            return;
        }

        match key.code {
            KeyCode::PageUp => {
                self.state.chat_scroll_from_bottom =
                    self.state.chat_scroll_from_bottom.saturating_add(8);
                return;
            }
            KeyCode::PageDown => {
                self.state.chat_scroll_from_bottom =
                    self.state.chat_scroll_from_bottom.saturating_sub(8);
                return;
            }
            _ => {}
        }

        match self.state.focus {
            MainFocus::Composer => {
                if key.code == KeyCode::Enter {
                    if key.modifiers.contains(KeyModifiers::SHIFT)
                        || key.modifiers.contains(KeyModifiers::ALT)
                    {
                        self.state.composer.insert_newline();
                    } else if let Some(text) = self.state.composer.submit() {
                        self.send_user_message(text).await;
                    }
                    return;
                }
                match key.code {
                    KeyCode::Char(c) if !ctrl => self.state.composer.insert_char(c),
                    KeyCode::Backspace => self.state.composer.backspace(),
                    KeyCode::Delete => self.state.composer.delete(),
                    KeyCode::Left => self.state.composer.move_left(),
                    KeyCode::Right => self.state.composer.move_right(),
                    KeyCode::Up => self.state.composer.move_up(),
                    KeyCode::Down => self.state.composer.move_down(),
                    KeyCode::Home => self.state.composer.move_home(),
                    KeyCode::End => self.state.composer.move_end(),
                    _ => {}
                }
            }
            MainFocus::Sidebar => {
                let len = self.state.filtered_conversations().len();
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.state.sidebar_selected = self.state.sidebar_selected.saturating_sub(1);
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if self.state.sidebar_selected + 1 < len {
                            self.state.sidebar_selected += 1;
                        }
                    }
                    KeyCode::Left => {
                        self.state.sidebar_filter = match self.state.sidebar_filter {
                            SidebarFilter::Recents => SidebarFilter::Archived,
                            SidebarFilter::Imported => SidebarFilter::Recents,
                            SidebarFilter::Bookmarks => SidebarFilter::Imported,
                            SidebarFilter::Archived => SidebarFilter::Bookmarks,
                        };
                        self.state.sidebar_selected = 0;
                    }
                    KeyCode::Right => {
                        self.state.sidebar_filter = match self.state.sidebar_filter {
                            SidebarFilter::Recents => SidebarFilter::Imported,
                            SidebarFilter::Imported => SidebarFilter::Bookmarks,
                            SidebarFilter::Bookmarks => SidebarFilter::Archived,
                            SidebarFilter::Archived => SidebarFilter::Recents,
                        };
                        self.state.sidebar_selected = 0;
                    }
                    KeyCode::Enter => {
                        if let Some(conv) = self
                            .state
                            .filtered_conversations()
                            .get(self.state.sidebar_selected)
                            .map(|c| (*c).clone())
                        {
                            self.open_conversation(conv).await;
                            self.state.focus = MainFocus::Composer;
                        }
                    }
                    KeyCode::Char('b') => {
                        if let Some(conv) = self
                            .state
                            .filtered_conversations()
                            .get(self.state.sidebar_selected)
                            .map(|c| (*c).clone())
                            && let Ok(bk) = self.storage.toggle_bookmark(&conv.id)
                        {
                            self.reload_conversations_from_db();
                            self.state.set_toast(
                                if bk { "Bookmarked" } else { "Removed bookmark" },
                                false,
                            );
                        }
                    }
                    KeyCode::Char('a') => {
                        if let Some(conv) = self
                            .state
                            .filtered_conversations()
                            .get(self.state.sidebar_selected)
                            .map(|c| (*c).clone())
                        {
                            let next = !conv.archived;
                            let _ = self.storage.set_archived(&conv.id, next);
                            if conv.source == ConversationSource::Native
                                && let Some(c) = &self.codex
                            {
                                let _ = if next {
                                    c.thread_archive(&conv.id).await
                                } else {
                                    c.thread_unarchive(&conv.id).await
                                };
                            }
                            self.reload_conversations_from_db();
                        }
                    }
                    KeyCode::Char('r') => {
                        if let Some(conv) = self
                            .state
                            .filtered_conversations()
                            .get(self.state.sidebar_selected)
                            .map(|c| (*c).clone())
                        {
                            self.state.modal = Some(Modal::RenameConversation {
                                conv_id: conv.id,
                                title_input: conv.title,
                            });
                        }
                    }
                    KeyCode::Char('i') => self.state.screen = Screen::Integrations,
                    KeyCode::Char('s') => self.state.screen = Screen::Settings,
                    _ => {}
                }
            }
            MainFocus::Messages => {
                let len = self.state.messages.len();
                if len == 0 {
                    return;
                }
                let cur = self.state.focused_message_idx.unwrap_or(len - 1);
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.state.focused_message_idx = Some(cur.saturating_sub(1));
                        self.state.focused_code_block_idx = None;
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.state.focused_message_idx = Some((cur + 1).min(len - 1));
                        self.state.focused_code_block_idx = None;
                    }
                    KeyCode::Char('y') => self.copy_focused_or_latest(false),
                    KeyCode::Char('M') => self.copy_focused_or_latest(true),
                    KeyCode::Char('c') => self.copy_focused_code_block(),
                    KeyCode::Char('[') => {
                        if !self.state.extracted_code_blocks.is_empty() {
                            let next = self
                                .state
                                .focused_code_block_idx
                                .unwrap_or(0)
                                .saturating_sub(1);
                            self.state.focused_code_block_idx = Some(next);
                        }
                    }
                    KeyCode::Char(']') if !self.state.extracted_code_blocks.is_empty() => {
                        let next = match self.state.focused_code_block_idx {
                            Some(i) => (i + 1).min(self.state.extracted_code_blocks.len() - 1),
                            None => 0,
                        };
                        self.state.focused_code_block_idx = Some(next);
                    }
                    _ => {}
                }
            }
        }
    }

    async fn handle_integrations_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.state.screen = if self.state.auth.is_authenticated() {
                    Screen::Main
                } else {
                    Screen::Welcome
                };
            }
            KeyCode::Tab => {
                self.state.integrations_tab = match self.state.integrations_tab {
                    IntegrationsTab::McpServers => IntegrationsTab::Plugins,
                    IntegrationsTab::Plugins => IntegrationsTab::McpServers,
                };
                self.state.integrations_selected = 0;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.state.integrations_selected =
                    self.state.integrations_selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let len = match self.state.integrations_tab {
                    IntegrationsTab::McpServers => self.state.mcp_servers.len(),
                    IntegrationsTab::Plugins => self.state.plugins.len(),
                };
                if self.state.integrations_selected + 1 < len {
                    self.state.integrations_selected += 1;
                }
            }
            KeyCode::Char('a') if self.state.integrations_tab == IntegrationsTab::McpServers => {
                self.state.modal = Some(Modal::AddMcpServer {
                    is_http: false,
                    name: String::new(),
                    endpoint_or_cmd: String::new(),
                    args_or_oauth: String::new(),
                    env_vars: String::new(),
                    active_field: 0,
                    error: None,
                });
            }
            KeyCode::Char('e') if self.state.integrations_tab == IntegrationsTab::McpServers => {
                if let Some(srv) = self
                    .state
                    .mcp_servers
                    .get(self.state.integrations_selected)
                    .cloned()
                {
                    if self.mcp_cfg.servers.contains_key(&srv.name) {
                        let _ = self.mcp_cfg.set_enabled(&srv.name, !srv.enabled);
                        let _ = self.mcp_cfg.save(&self.paths.mcp_file);
                        self.state.mcp_servers = merge_mcp_view(&self.mcp_cfg, &self.runtime_mcp);
                        self.state.set_toast(
                            format!(
                                "{} {}",
                                srv.name,
                                if !srv.enabled { "enabled" } else { "disabled" }
                            ),
                            false,
                        );
                    } else {
                        self.state.set_toast(
                            "Server is managed in Codex config.toml; Chaty does not silently edit global Codex config.",
                            false,
                        );
                    }
                }
            }
            KeyCode::Char('d') => match self.state.integrations_tab {
                IntegrationsTab::McpServers => {
                    if let Some(srv) = self
                        .state
                        .mcp_servers
                        .get(self.state.integrations_selected)
                        .cloned()
                    {
                        if self.mcp_cfg.remove(&srv.name) {
                            let _ = self.mcp_cfg.save(&self.paths.mcp_file);
                            self.state.mcp_servers =
                                merge_mcp_view(&self.mcp_cfg, &self.runtime_mcp);
                            self.state.set_toast(format!("Removed {}", srv.name), false);
                        } else {
                            self.state.set_toast(
                                "Read-only Codex server; manage via `codex mcp remove`.",
                                true,
                            );
                        }
                    }
                }
                IntegrationsTab::Plugins => {
                    if let Some(p) = self.state.plugins.get(self.state.integrations_selected) {
                        let id = p.manifest.id.clone();
                        let _ = self.plugins.uninstall(&id);
                        let _ = self.plugins.save(&self.paths.plugins_file);
                        self.state.plugins = self.plugins.state.plugins.values().cloned().collect();
                        self.state
                            .set_toast(format!("Uninstalled plugin {id}"), false);
                    }
                }
            },
            KeyCode::Char('i') | KeyCode::Enter
                if self.state.integrations_tab == IntegrationsTab::McpServers =>
            {
                if let Some(srv) = self.state.mcp_servers.get(self.state.integrations_selected) {
                    self.state.modal = Some(Modal::McpInspect {
                        server_name: srv.name.clone(),
                    });
                }
            }
            KeyCode::Enter if self.state.integrations_tab == IntegrationsTab::Plugins => {
                if let Some(p) = self.state.plugins.get(self.state.integrations_selected) {
                    let id = p.manifest.id.clone();
                    let res = if !p.installed {
                        self.plugins.install_and_approve(&id)
                    } else {
                        self.plugins.set_enabled(&id, !p.enabled)
                    };
                    match res {
                        Ok(()) => {
                            let _ = self.plugins.save(&self.paths.plugins_file);
                            self.state.plugins =
                                self.plugins.state.plugins.values().cloned().collect();
                            self.state.set_toast(format!("Updated plugin {id}"), false);
                        }
                        Err(e) => self.state.set_toast(e.to_string(), true),
                    }
                }
            }
            KeyCode::Char('o') if self.state.integrations_tab == IntegrationsTab::McpServers => {
                if let (Some(client), Some(srv)) = (
                    self.codex.as_ref(),
                    self.state.mcp_servers.get(self.state.integrations_selected),
                ) {
                    let name = srv.name.clone();
                    self.state.anim.ops.mcp_connecting = true;
                    match client.mcp_oauth_login(&name).await {
                        Ok((url, _)) => {
                            self.state.anim.ops.mcp_connecting = false;
                            if validate_https_url(&url, false).is_ok() {
                                let _ = open_url_in_browser(&url);
                                self.state
                                    .set_toast(format!("Opened OAuth login for {name}"), false);
                            } else {
                                self.state
                                    .set_toast("Blocked non-HTTPS OAuth URL for security", true);
                            }
                        }
                        Err(e) => {
                            self.state.anim.ops.mcp_connecting = false;
                            self.state.set_toast(e.to_string(), true);
                        }
                    }
                }
            }
            KeyCode::Char('r') if self.state.integrations_tab == IntegrationsTab::McpServers => {
                if let Some(client) = self.codex.as_ref() {
                    self.state.anim.ops.mcp_connecting = true;
                    let _ = client.mcp_reload().await;
                    if let Ok(list) = client.mcp_server_status_list().await {
                        self.runtime_mcp = list;
                        self.state.mcp_servers = merge_mcp_view(&self.mcp_cfg, &self.runtime_mcp);
                        self.state.set_toast("Reloaded MCP servers", false);
                    }
                    self.state.anim.ops.mcp_connecting = false;
                }
            }
            _ => {}
        }
    }

    async fn handle_settings_key(&mut self, key: KeyEvent) {
        let all = SettingsCategory::ALL;
        let idx = all
            .iter()
            .position(|c| *c == self.state.settings_category)
            .unwrap_or(0);
        match key.code {
            KeyCode::Esc => {
                self.state.screen = if self.state.auth.is_authenticated() {
                    Screen::Main
                } else {
                    Screen::Welcome
                };
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.state.settings_category = all[idx.saturating_sub(1)];
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.state.settings_category = all[(idx + 1).min(all.len() - 1)];
            }
            KeyCode::Char('1') if self.state.settings_category == SettingsCategory::Account => {
                self.execute_settings_toggle(SettingsToggle::SignInBrowser)
                    .await;
            }
            KeyCode::Char('2') if self.state.settings_category == SettingsCategory::Account => {
                self.execute_settings_toggle(SettingsToggle::SignInDevice)
                    .await;
            }
            KeyCode::Char('l') if self.state.settings_category == SettingsCategory::Account => {
                self.logout().await;
            }
            KeyCode::Char('i')
                if self.state.settings_category == SettingsCategory::Conversations =>
            {
                self.execute_settings_toggle(SettingsToggle::ImportArchive)
                    .await;
            }
            KeyCode::Char('1') if self.state.settings_category == SettingsCategory::Appearance => {
                self.set_amoled_accent(AmoledAccent::Blue);
            }
            KeyCode::Char('2') if self.state.settings_category == SettingsCategory::Appearance => {
                self.set_amoled_accent(AmoledAccent::Orange);
            }
            KeyCode::Char('3') if self.state.settings_category == SettingsCategory::Appearance => {
                self.set_amoled_accent(AmoledAccent::Pink);
            }
            KeyCode::Char('4') if self.state.settings_category == SettingsCategory::Appearance => {
                self.set_amoled_accent(AmoledAccent::Green);
            }
            KeyCode::Char('b') if self.state.settings_category == SettingsCategory::Appearance => {
                self.execute_settings_toggle(SettingsToggle::ToggleSidebar)
                    .await;
            }
            KeyCode::Char('a') if self.state.settings_category == SettingsCategory::Appearance => {
                self.execute_settings_toggle(SettingsToggle::ToggleAnimations)
                    .await;
            }
            KeyCode::Char('m') if self.state.settings_category == SettingsCategory::Appearance => {
                self.execute_settings_toggle(SettingsToggle::ToggleMouse)
                    .await;
            }
            KeyCode::Enter => match self.state.settings_category {
                SettingsCategory::Models => {
                    self.state.modal = Some(Modal::ModelSelector { selected: 0 });
                }
                SettingsCategory::Appearance => {
                    self.state.modal = Some(Modal::ThemeSelector { selected: 0 });
                }
                SettingsCategory::Integrations => {
                    self.state.screen = Screen::Integrations;
                }
                _ => {}
            },
            _ => {}
        }
    }

    async fn handle_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.state.modal.take() else {
            return;
        };

        match modal {
            Modal::CommandPalette {
                mut query,
                mut selected,
            } => {
                let cmds = self.state.filtered_palette(&query);
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                        self.state.modal = Some(Modal::CommandPalette { query, selected });
                    }
                    KeyCode::Down => {
                        if selected + 1 < cmds.len() {
                            selected += 1;
                        }
                        self.state.modal = Some(Modal::CommandPalette { query, selected });
                    }
                    KeyCode::Enter => {
                        if let Some(cmd) = cmds.get(selected) {
                            self.execute_palette_action(cmd.action).await;
                        }
                    }
                    KeyCode::Backspace => {
                        query.pop();
                        self.state.modal = Some(Modal::CommandPalette { query, selected: 0 });
                    }
                    KeyCode::Char(c) => {
                        query.push(c);
                        self.state.modal = Some(Modal::CommandPalette { query, selected: 0 });
                    }
                    _ => {
                        self.state.modal = Some(Modal::CommandPalette { query, selected });
                    }
                }
            }
            Modal::ModelSelector { mut selected } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Up => {
                    selected = selected.saturating_sub(1);
                    self.state.modal = Some(Modal::ModelSelector { selected });
                }
                KeyCode::Down => {
                    if selected + 1 < self.state.models.len() {
                        selected += 1;
                    }
                    self.state.modal = Some(Modal::ModelSelector { selected });
                }
                KeyCode::Enter => {
                    if let Some(m) = self.state.models.get(selected).cloned() {
                        self.state.selected_model = Some(m.model.clone());
                        self.state.config.selected_model = Some(m.model.clone());
                        let _ = self.state.config.save(&self.paths.config_file);
                        self.state.usage_limit_notice = None;
                        self.state
                            .set_toast(format!("Selected model {}", m.display_name), false);
                    }
                }
                _ => self.state.modal = Some(Modal::ModelSelector { selected }),
            },
            Modal::ThemeSelector { mut selected } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Up => {
                    selected = selected.saturating_sub(1);
                    self.state.modal = Some(Modal::ThemeSelector { selected });
                }
                KeyCode::Down => {
                    if selected + 1 < self.state.available_themes.len() {
                        selected += 1;
                    }
                    self.state.modal = Some(Modal::ThemeSelector { selected });
                }
                KeyCode::Enter => {
                    if let Some((id, name)) = self.state.available_themes.get(selected).cloned() {
                        self.state.config.theme = id;
                        let _ = self.state.config.save(&self.paths.config_file);
                        self.state.set_toast(format!("Theme: {name}"), false);
                    }
                }
                _ => self.state.modal = Some(Modal::ThemeSelector { selected }),
            },
            Modal::Search {
                mut query,
                mut hits,
                mut selected,
            } => match key.code {
                KeyCode::Esc => {
                    self.state.anim.ops.searching = false;
                }
                KeyCode::Up => {
                    selected = selected.saturating_sub(1);
                    self.state.modal = Some(Modal::Search {
                        query,
                        hits,
                        selected,
                    });
                }
                KeyCode::Down => {
                    if selected + 1 < hits.len() {
                        selected += 1;
                    }
                    self.state.modal = Some(Modal::Search {
                        query,
                        hits,
                        selected,
                    });
                }
                KeyCode::Enter => {
                    self.state.anim.ops.searching = false;
                    if let Some(hit) = hits.get(selected)
                        && let Ok(Some(conv)) = self.storage.get_conversation(&hit.conversation_id)
                    {
                        self.open_conversation(conv).await;
                    }
                }
                KeyCode::Backspace => {
                    query.pop();
                    self.state.anim.ops.searching = !query.is_empty();
                    hits = self.storage.search(&query, 25).unwrap_or_default();
                    self.state.anim.ops.searching = false;
                    self.state.modal = Some(Modal::Search {
                        query,
                        hits,
                        selected: 0,
                    });
                }
                KeyCode::Char(c) => {
                    query.push(c);
                    self.state.anim.ops.searching = true;
                    hits = self.storage.search(&query, 25).unwrap_or_default();
                    self.state.anim.ops.searching = false;
                    self.state.modal = Some(Modal::Search {
                        query,
                        hits,
                        selected: 0,
                    });
                }
                _ => {
                    self.state.modal = Some(Modal::Search {
                        query,
                        hits,
                        selected,
                    });
                }
            },
            Modal::ImportArchive { mut path_input, .. } => match key.code {
                KeyCode::Esc => {
                    self.state.anim.ops.importing_history = false;
                }
                KeyCode::Enter => {
                    let trimmed = expand_tilde(path_input.trim());
                    self.state.anim.ops.importing_history = true;
                    let res = self.import_zip_path(&trimmed);
                    self.state.anim.ops.importing_history = false;
                    match res {
                        Ok((convs, msgs)) => {
                            self.state.sidebar_filter = SidebarFilter::Imported;
                            self.reload_conversations_from_db();
                            self.state.set_toast(
                                format!("Imported {convs} conversations ({msgs} messages)"),
                                false,
                            );
                        }
                        Err(e) => {
                            self.state.modal = Some(Modal::ImportArchive {
                                path_input,
                                error: Some(e.to_string()),
                            });
                        }
                    }
                }
                KeyCode::Backspace => {
                    path_input.pop();
                    self.state.modal = Some(Modal::ImportArchive {
                        path_input,
                        error: None,
                    });
                }
                KeyCode::Char(c) => {
                    path_input.push(c);
                    self.state.modal = Some(Modal::ImportArchive {
                        path_input,
                        error: None,
                    });
                }
                _ => {
                    self.state.modal = Some(Modal::ImportArchive {
                        path_input,
                        error: None,
                    });
                }
            },
            Modal::ContinueImport {
                source_conv_id,
                source_title,
                messages,
                mut selected_map,
                mut cursor,
                ..
            } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Up => {
                    cursor = cursor.saturating_sub(1);
                    let preview_text = rebuild_preview(&source_title, &messages, &selected_map);
                    self.state.modal = Some(Modal::ContinueImport {
                        source_conv_id,
                        source_title,
                        messages,
                        selected_map,
                        cursor,
                        preview_text,
                    });
                }
                KeyCode::Down => {
                    if cursor + 1 < messages.len() {
                        cursor += 1;
                    }
                    let preview_text = rebuild_preview(&source_title, &messages, &selected_map);
                    self.state.modal = Some(Modal::ContinueImport {
                        source_conv_id,
                        source_title,
                        messages,
                        selected_map,
                        cursor,
                        preview_text,
                    });
                }
                KeyCode::Char(' ') => {
                    let cur_val = *selected_map.get(&cursor).unwrap_or(&true);
                    selected_map.insert(cursor, !cur_val);
                    let preview_text = rebuild_preview(&source_title, &messages, &selected_map);
                    self.state.modal = Some(Modal::ContinueImport {
                        source_conv_id,
                        source_title,
                        messages,
                        selected_map,
                        cursor,
                        preview_text,
                    });
                }
                KeyCode::Enter => {
                    let chosen: Vec<Message> = messages
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *selected_map.get(i).unwrap_or(&true))
                        .map(|(_, m)| m.clone())
                        .collect();
                    if chosen.is_empty() {
                        self.state
                            .set_toast("Select at least one message to continue", true);
                    } else {
                        let ctx = build_continuation_context(&source_title, &chosen, 16_000);
                        self.continue_in_new_thread(&source_conv_id, &source_title, ctx)
                            .await;
                    }
                }
                _ => {
                    let preview_text = rebuild_preview(&source_title, &messages, &selected_map);
                    self.state.modal = Some(Modal::ContinueImport {
                        source_conv_id,
                        source_title,
                        messages,
                        selected_map,
                        cursor,
                        preview_text,
                    });
                }
            },
            Modal::Approval(req) => {
                let decision = match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => Some(ApprovalChoice::AcceptOnce),
                    KeyCode::Char('s') | KeyCode::Char('S') => {
                        Some(ApprovalChoice::AcceptForSession)
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                        Some(ApprovalChoice::Decline)
                    }
                    _ => None,
                };
                if let Some(choice) = decision {
                    if let Some(client) = &self.codex {
                        let _ = client
                            .respond_approval(req.rpc_id.clone(), &req.kind, choice)
                            .await;
                    }
                    let (srv, tool, summary) = match &req.kind {
                        ApprovalKind::McpElicitation {
                            server_name,
                            message,
                            ..
                        } => (server_name.as_str(), "elicitation", message.as_str()),
                        ApprovalKind::CommandExecution { command, .. } => (
                            "runtime",
                            "commandExecution",
                            command.as_deref().unwrap_or("command"),
                        ),
                        ApprovalKind::FileChange { reason, .. } => (
                            "runtime",
                            "fileChange",
                            reason.as_deref().unwrap_or("file change"),
                        ),
                        _ => ("runtime", "permission", "approval"),
                    };
                    let dec_str = match choice {
                        ApprovalChoice::AcceptOnce => "approved",
                        ApprovalChoice::AcceptForSession => "approved_session",
                        ApprovalChoice::Decline => "denied",
                    };
                    let _ = self.storage.record_mcp_audit(srv, tool, dec_str, summary);
                } else {
                    self.state.modal = Some(Modal::Approval(req));
                }
            }
            Modal::AddMcpServer {
                mut is_http,
                mut name,
                mut endpoint_or_cmd,
                mut args_or_oauth,
                mut env_vars,
                mut active_field,
                ..
            } => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('t') {
                    is_http = !is_http;
                    self.state.modal = Some(Modal::AddMcpServer {
                        is_http,
                        name,
                        endpoint_or_cmd,
                        args_or_oauth,
                        env_vars,
                        active_field,
                        error: None,
                    });
                    return;
                }
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Tab | KeyCode::Down => {
                        active_field = (active_field + 1) % 4;
                        self.state.modal = Some(Modal::AddMcpServer {
                            is_http,
                            name,
                            endpoint_or_cmd,
                            args_or_oauth,
                            env_vars,
                            active_field,
                            error: None,
                        });
                    }
                    KeyCode::Up => {
                        active_field = (active_field + 3) % 4;
                        self.state.modal = Some(Modal::AddMcpServer {
                            is_http,
                            name,
                            endpoint_or_cmd,
                            args_or_oauth,
                            env_vars,
                            active_field,
                            error: None,
                        });
                    }
                    KeyCode::Enter => {
                        let transport = if is_http {
                            McpTransportConfig::Http {
                                url: endpoint_or_cmd.trim().to_string(),
                                oauth_supported: args_or_oauth.trim().eq_ignore_ascii_case("yes"),
                            }
                        } else {
                            let args = args_or_oauth
                                .split_whitespace()
                                .map(|s| s.to_string())
                                .collect();
                            let envs = env_vars
                                .split(',')
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            McpTransportConfig::Stdio {
                                command: endpoint_or_cmd.trim().to_string(),
                                args,
                                env_vars: envs,
                                cwd: None,
                            }
                        };
                        let cfg = LocalMcpServerConfig {
                            name: name.trim().to_string(),
                            transport,
                            enabled: true,
                            approved_by_user: true,
                            approval_mode: ServerApprovalMode::AskEachTime,
                            permissions_summary: vec![
                                "Explicit user approval required before sensitive actions".into(),
                            ],
                            external_cost_disclosure: None,
                        };
                        match self.mcp_cfg.add_or_update(cfg) {
                            Ok(()) => {
                                let _ = self.mcp_cfg.save(&self.paths.mcp_file);
                                self.state.mcp_servers =
                                    merge_mcp_view(&self.mcp_cfg, &self.runtime_mcp);
                                self.state.set_toast(
                                    "Saved MCP server to ~/.config/chaty/mcp.toml",
                                    false,
                                );
                            }
                            Err(e) => {
                                self.state.modal = Some(Modal::AddMcpServer {
                                    is_http,
                                    name,
                                    endpoint_or_cmd,
                                    args_or_oauth,
                                    env_vars,
                                    active_field,
                                    error: Some(e.to_string()),
                                });
                            }
                        }
                    }
                    KeyCode::Backspace => {
                        let target = match active_field {
                            0 => &mut name,
                            1 => &mut endpoint_or_cmd,
                            2 => &mut args_or_oauth,
                            _ => &mut env_vars,
                        };
                        target.pop();
                        self.state.modal = Some(Modal::AddMcpServer {
                            is_http,
                            name,
                            endpoint_or_cmd,
                            args_or_oauth,
                            env_vars,
                            active_field,
                            error: None,
                        });
                    }
                    KeyCode::Char(c) => {
                        let target = match active_field {
                            0 => &mut name,
                            1 => &mut endpoint_or_cmd,
                            2 => &mut args_or_oauth,
                            _ => &mut env_vars,
                        };
                        target.push(c);
                        self.state.modal = Some(Modal::AddMcpServer {
                            is_http,
                            name,
                            endpoint_or_cmd,
                            args_or_oauth,
                            env_vars,
                            active_field,
                            error: None,
                        });
                    }
                    _ => {
                        self.state.modal = Some(Modal::AddMcpServer {
                            is_http,
                            name,
                            endpoint_or_cmd,
                            args_or_oauth,
                            env_vars,
                            active_field,
                            error: None,
                        });
                    }
                }
            }
            Modal::McpInspect { server_name } => {
                if !matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                    self.state.modal = Some(Modal::McpInspect { server_name });
                }
            }
            Modal::DeviceCodeAuth {
                verification_url,
                user_code,
            } => {
                if key.code == KeyCode::Esc {
                    self.cancel_active_login();
                } else {
                    self.state.modal = Some(Modal::DeviceCodeAuth {
                        verification_url,
                        user_code,
                    });
                }
            }
            Modal::RenameConversation {
                conv_id,
                mut title_input,
            } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let clean = title_input.trim().to_string();
                    if !clean.is_empty() {
                        let _ = self.storage.rename_conversation(&conv_id, &clean);
                        if let Some(client) = &self.codex {
                            let _ = client.thread_name_set(&conv_id, &clean).await;
                        }
                        self.reload_conversations_from_db();
                        if let Some(active) = &mut self.state.active_conversation
                            && active.id == conv_id
                        {
                            active.title = clean;
                        }
                    }
                }
                KeyCode::Backspace => {
                    title_input.pop();
                    self.state.modal = Some(Modal::RenameConversation {
                        conv_id,
                        title_input,
                    });
                }
                KeyCode::Char(c) => {
                    title_input.push(c);
                    self.state.modal = Some(Modal::RenameConversation {
                        conv_id,
                        title_input,
                    });
                }
                _ => {
                    self.state.modal = Some(Modal::RenameConversation {
                        conv_id,
                        title_input,
                    });
                }
            },
        }
    }

    async fn execute_palette_action(&mut self, action: PaletteAction) {
        match action {
            PaletteAction::NewChat => self.new_chat().await,
            PaletteAction::Search => {
                self.state.modal = Some(Modal::Search {
                    query: String::new(),
                    hits: Vec::new(),
                    selected: 0,
                });
            }
            PaletteAction::SelectModel => {
                self.state.modal = Some(Modal::ModelSelector { selected: 0 });
            }
            PaletteAction::SelectTheme => {
                self.state.modal = Some(Modal::ThemeSelector { selected: 0 });
            }
            PaletteAction::CycleAmoledAccent => {
                let next = self.state.config.appearance.amoled_accent.next();
                self.set_amoled_accent(next);
            }
            PaletteAction::CopyResponse => self.copy_focused_or_latest(false),
            PaletteAction::CopyMarkdown => self.copy_focused_or_latest(true),
            PaletteAction::CopyCodeBlock => self.copy_focused_code_block(),
            PaletteAction::ImportHistory => {
                self.state.modal = Some(Modal::ImportArchive {
                    path_input: String::new(),
                    error: None,
                });
            }
            PaletteAction::ContinueImported => {
                if let Some(conv) = &self.state.active_conversation
                    && conv.source == ConversationSource::Imported
                {
                    let mut map = HashMap::new();
                    for i in 0..self.state.messages.len() {
                        map.insert(i, true);
                    }
                    let preview_text = rebuild_preview(&conv.title, &self.state.messages, &map);
                    self.state.modal = Some(Modal::ContinueImport {
                        source_conv_id: conv.id.clone(),
                        source_title: conv.title.clone(),
                        messages: self.state.messages.clone(),
                        selected_map: map,
                        cursor: 0,
                        preview_text,
                    });
                } else {
                    self.state.set_toast(
                        "Open an imported conversation first to continue it in a new thread.",
                        true,
                    );
                }
            }
            PaletteAction::Integrations => self.state.screen = Screen::Integrations,
            PaletteAction::Settings => self.state.screen = Screen::Settings,
            PaletteAction::ToggleSidebar => {
                self.state.sidebar_visible = !self.state.sidebar_visible;
            }
            PaletteAction::Help => self.state.screen = Screen::Help,
            PaletteAction::Logout => self.logout().await,
            PaletteAction::Quit => self.should_quit = true,
        }
    }

    pub fn start_browser_login(&mut self) {
        let Some(client) = self.codex.clone() else {
            self.state.set_auth(AuthFlowState::RuntimeUnavailable(
                "Codex App Server is not connected.".into(),
            ));
            return;
        };
        self.state.welcome_status = None;
        self.state.set_auth(AuthFlowState::StartingLogin);

        let tx = self.action_tx.clone();
        tokio::spawn(async move {
            let res = client
                .account_login_chatgpt()
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(InternalAction::LoginStarted(res));
        });
    }

    pub fn start_device_code_login(&mut self) {
        let Some(client) = self.codex.clone() else {
            self.state.set_auth(AuthFlowState::RuntimeUnavailable(
                "Codex App Server is not connected.".into(),
            ));
            return;
        };
        self.state.welcome_status = None;
        self.state.set_auth(AuthFlowState::StartingLogin);

        let tx = self.action_tx.clone();
        tokio::spawn(async move {
            let res = client
                .account_login_device_code()
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(InternalAction::LoginStarted(res));
        });
    }

    pub fn cancel_active_login(&mut self) {
        if let (Some(client), Some(lid)) = (self.codex.clone(), self.active_login_id.take()) {
            tokio::spawn(async move {
                let _ = client.account_login_cancel(&lid).await;
            });
        }
        self.auth_poll_inflight = false;
        self.state.modal = None;
        self.state.set_auth(AuthFlowState::Unauthenticated);
        self.state.welcome_status = Some("Sign-in cancelled.".into());
    }

    fn copy_active_auth_url(&mut self) {
        let url = match &self.state.auth {
            AuthFlowState::WaitingForBrowser { auth_url, .. } => Some(auth_url.clone()),
            AuthFlowState::WaitingForDeviceCode {
                verification_url, ..
            } => Some(verification_url.clone()),
            _ => None,
        };
        if let Some(u) = url {
            match self.clipboard.copy_text(&u) {
                Ok(provider) => self.state.set_toast(
                    format!("Copied sign-in URL to clipboard ({provider})"),
                    false,
                ),
                Err(e) => self.state.set_toast(e.to_string(), true),
            }
        }
    }

    async fn logout(&mut self) {
        if let Some(client) = self.codex.as_ref() {
            let _ = client.account_logout().await;
        }
        self.active_login_id = None;
        self.state.anim.ops.clear_all();
        self.state.models.clear();
        self.state.set_auth(AuthFlowState::Unauthenticated);
        self.state.screen = Screen::Welcome;
        self.state.welcome_status = Some("Signed out.".into());
    }

    async fn new_chat(&mut self) {
        self.state.active_conversation = None;
        self.state.messages.clear();
        self.state.streaming_buffer.clear();
        self.state.streaming_reasoning.clear();
        self.state.streaming_turn_id = None;
        self.state.anim.ops.generating_response = false;
        self.state.anim.ops.sending_message = false;
        self.state.usage_limit_notice = None;
        self.state.focused_message_idx = None;
        self.state.focused_code_block_idx = None;
        self.state.chat_scroll_from_bottom = 0;
        self.state.focus = MainFocus::Composer;
    }

    async fn open_conversation(&mut self, conv: Conversation) {
        let id = conv.id.clone();
        let source = conv.source;
        self.state.active_conversation = Some(conv);
        self.state.messages = self.storage.get_messages(&id).unwrap_or_default();
        self.state.focused_message_idx = None;
        self.state.focused_code_block_idx = None;
        self.state.chat_scroll_from_bottom = 0;

        if source == ConversationSource::Native
            && let Some(client) = self.codex.as_ref()
            && self.state.auth.is_authenticated()
            && let Ok((updated, msgs)) = client
                .thread_resume(
                    &id,
                    self.state.selected_model.as_deref(),
                    &self.state.config.security.approval_policy,
                    &self.state.config.security.sandbox_mode,
                )
                .await
        {
            let _ = self.storage.upsert_conversation(&updated);
            for m in &msgs {
                let _ = self.storage.upsert_message(m, &updated.title);
            }
            if !msgs.is_empty() {
                self.state.messages = msgs;
            }
            self.state.active_conversation = Some(updated);
        }
    }

    pub async fn send_user_message(&mut self, text: String) {
        if let Some(notice) = &self.state.usage_limit_notice {
            self.state.composer.set_text(&text);
            self.state.set_toast(
                format!(
                    "Usage limit reached for {}. Wait until allowance resets.",
                    notice.model
                ),
                true,
            );
            return;
        }
        match &self.state.auth {
            AuthFlowState::Authenticated { .. } => {}
            AuthFlowState::RefreshingSession | AuthFlowState::VerifyingAuthentication => {
                self.state.composer.set_text(&text);
                self.state
                    .set_toast("Verifying ChatGPT session — please wait a moment.", false);
                return;
            }
            AuthFlowState::ApiKeyBlocked => {
                self.state.composer.set_text(&text);
                self.state.set_toast(
                    "Blocked API-key billing. Sign in with your ChatGPT account first.",
                    true,
                );
                self.state.screen = Screen::Welcome;
                return;
            }
            AuthFlowState::AuthenticationExpired(msg) => {
                let err = msg.clone();
                self.state.composer.set_text(&text);
                self.state.set_toast(
                    format!("Session expired ({err}) — please sign in again."),
                    true,
                );
                self.state.screen = Screen::Welcome;
                return;
            }
            _ => {
                self.state.composer.set_text(&text);
                self.state
                    .set_toast("Sign in with ChatGPT to send messages.", true);
                self.state.screen = Screen::Welcome;
                return;
            }
        }

        if self
            .state
            .active_conversation
            .as_ref()
            .is_some_and(|c| c.source == ConversationSource::Imported)
        {
            self.state.composer.set_text(&text);
            self.state.set_toast(
                "Imported conversations are read-only. Use Ctrl+K → Continue Imported Conversation.",
                true,
            );
            return;
        }

        let Some(client) = self.codex.clone() else {
            self.state.composer.set_text(&text);
            self.state
                .set_toast("Codex App Server is disconnected.", true);
            return;
        };

        self.state.anim.ops.sending_message = true;

        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "/tmp".to_string());

        let conv = if let Some(c) = self.state.active_conversation.clone() {
            c
        } else {
            match client
                .thread_start(
                    self.state.selected_model.as_deref(),
                    &cwd,
                    &self.state.config.security.approval_policy,
                    &self.state.config.security.sandbox_mode,
                )
                .await
            {
                Ok(mut c) => {
                    c.title = text
                        .lines()
                        .next()
                        .unwrap_or("New chat")
                        .chars()
                        .take(60)
                        .collect();
                    let _ = self.storage.upsert_conversation(&c);
                    let _ = client.thread_name_set(&c.id, &c.title).await;
                    self.state.active_conversation = Some(c.clone());
                    self.reload_conversations_from_db();
                    c
                }
                Err(e) => {
                    self.state.anim.ops.sending_message = false;
                    self.state.composer.set_text(&text);
                    if matches!(e, ChatyError::AuthExpired(_)) {
                        self.state
                            .set_auth(AuthFlowState::AuthenticationExpired(e.to_string()));
                    } else {
                        self.state
                            .set_toast(format!("Failed starting thread: {e}"), true);
                    }
                    return;
                }
            }
        };

        let user_msg = Message {
            id: format!(
                "local-user-{}",
                Utc::now().timestamp_nanos_opt().unwrap_or(0)
            ),
            conversation_id: conv.id.clone(),
            seq: self.state.messages.len() as i64,
            role: MessageRole::User,
            content: text.clone(),
            raw_markdown: text.clone(),
            model: self.state.selected_model.clone(),
            tool_name: None,
            tool_server: None,
            tool_status: None,
            mcp_app_uri: None,
            created_at: Utc::now().timestamp(),
        };

        match client
            .turn_start(
                &conv.id,
                &text,
                self.state.selected_model.as_deref(),
                Some(&self.state.config.security.approval_policy),
            )
            .await
        {
            Ok(turn_id) => {
                self.state.anim.ops.sending_message = false;
                self.state.anim.ops.generating_response = true;
                let _ = self.storage.upsert_message(&user_msg, &conv.title);
                self.state.messages.push(user_msg);
                self.state.streaming_turn_id = Some(turn_id);
                self.state.streaming_buffer.clear();
                self.state.streaming_reasoning.clear();
                self.state.chat_scroll_from_bottom = 0;
            }
            Err(e) => {
                self.state.anim.ops.sending_message = false;
                self.state.anim.ops.generating_response = false;
                self.state.composer.set_text(&text);
                if matches!(e, ChatyError::AuthExpired(_)) {
                    self.state
                        .set_auth(AuthFlowState::AuthenticationExpired(e.to_string()));
                } else if e.to_string().to_lowercase().contains("limit") {
                    self.state.usage_limit_notice = Some(UsageLimitNotice {
                        model: self.state.effective_model_display(),
                        message: e.to_string(),
                        reset_at: self
                            .state
                            .rate_limits
                            .as_ref()
                            .and_then(|r| r.primary.as_ref())
                            .and_then(|p| p.resets_at),
                        rate_limit_type: None,
                    });
                } else {
                    self.state.set_toast(e.to_string(), true);
                }
            }
        }
    }

    async fn continue_in_new_thread(
        &mut self,
        source_id: &str,
        source_title: &str,
        context_text: String,
    ) {
        let Some(client) = self.codex.clone() else {
            self.state.set_toast(
                "Connect to Codex App Server first to continue online.",
                true,
            );
            return;
        };
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "/tmp".to_string());

        match client
            .thread_start(
                self.state.selected_model.as_deref(),
                &cwd,
                &self.state.config.security.approval_policy,
                &self.state.config.security.sandbox_mode,
            )
            .await
        {
            Ok(mut new_conv) => {
                new_conv.title = format!("[Continued] {source_title}")
                    .chars()
                    .take(80)
                    .collect();
                new_conv.continued_from_id = Some(source_id.to_string());
                let _ = self.storage.upsert_conversation(&new_conv);
                let _ = client.thread_name_set(&new_conv.id, &new_conv.title).await;

                let injected = client
                    .thread_inject_message(&new_conv.id, "user", &context_text)
                    .await
                    .is_ok();

                let seed_msg = Message {
                    id: format!(
                        "cont-seed-{}",
                        Utc::now().timestamp_nanos_opt().unwrap_or(0)
                    ),
                    conversation_id: new_conv.id.clone(),
                    seq: 0,
                    role: MessageRole::System,
                    content: context_text.clone(),
                    raw_markdown: context_text.clone(),
                    model: None,
                    tool_name: None,
                    tool_server: None,
                    tool_status: None,
                    mcp_app_uri: None,
                    created_at: Utc::now().timestamp(),
                };
                let _ = self.storage.upsert_message(&seed_msg, &new_conv.title);

                self.state.active_conversation = Some(new_conv);
                self.state.messages = vec![seed_msg];
                self.state.sidebar_filter = SidebarFilter::Recents;
                self.reload_conversations_from_db();

                if injected {
                    self.state
                        .set_toast("Created new thread with approved imported context.", false);
                } else {
                    self.state
                        .composer
                        .set_text(&format!("{context_text}\n\nContinue from this context:"));
                    self.state.set_toast(
                        "New thread ready; review context in composer and press Enter to send.",
                        false,
                    );
                }
            }
            Err(e) => self
                .state
                .set_toast(format!("Failed creating thread: {e}"), true),
        }
    }

    pub async fn handle_codex_event(&mut self, ev: CodexEvent) {
        match ev {
            CodexEvent::TurnStarted { turn_id, .. } => {
                self.state.streaming_turn_id = Some(turn_id);
                self.state.anim.ops.sending_message = false;
                self.state.anim.ops.generating_response = true;
            }
            CodexEvent::AgentMessageDelta { delta, .. } => {
                self.state.streaming_buffer.push_str(&delta);
            }
            CodexEvent::ReasoningDelta { delta, .. } => {
                self.state.streaming_reasoning.push_str(&delta);
            }
            CodexEvent::ItemStarted { item, .. } => {
                let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if kind == "mcpToolCall" {
                    self.state.anim.ops.mcp_tool_running = true;
                    let srv = item.get("server").and_then(|v| v.as_str()).unwrap_or("mcp");
                    let tool = item.get("tool").and_then(|v| v.as_str()).unwrap_or("tool");
                    self.state
                        .set_toast(format!("Running MCP tool {srv}.{tool}..."), false);
                }
            }
            CodexEvent::McpToolProgress { message, .. } => {
                if !message.is_empty() {
                    self.state.set_toast(message, false);
                }
            }
            CodexEvent::ItemCompleted {
                thread_id, item, ..
            } => {
                let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if kind == "mcpToolCall" {
                    self.state.anim.ops.mcp_tool_running = false;
                    let seq = self.state.messages.len() as i64;
                    if let Some(msg) =
                        parse_thread_item_to_message(&item, &thread_id, seq, Utc::now().timestamp())
                    {
                        let title = self
                            .state
                            .active_conversation
                            .as_ref()
                            .map(|c| c.title.as_str())
                            .unwrap_or("Conversation");
                        let _ = self.storage.upsert_message(&msg, title);
                        self.state.messages.push(msg);
                    }
                }
            }
            CodexEvent::TurnCompleted {
                thread_id,
                turn_id,
                status,
                error_message,
                error_code,
            } => {
                let text = std::mem::take(&mut self.state.streaming_buffer);
                self.state.streaming_reasoning.clear();
                self.state.streaming_turn_id = None;
                self.state.anim.ops.generating_response = false;
                self.state.anim.ops.sending_message = false;
                self.state.anim.ops.mcp_tool_running = false;

                if !text.trim().is_empty() {
                    let msg = Message {
                        id: format!("asst-{turn_id}-{}", self.state.messages.len()),
                        conversation_id: thread_id.clone(),
                        seq: self.state.messages.len() as i64,
                        role: MessageRole::Assistant,
                        content: markdown_to_plain_text(&text),
                        raw_markdown: text,
                        model: self.state.selected_model.clone(),
                        tool_name: None,
                        tool_server: None,
                        tool_status: None,
                        mcp_app_uri: None,
                        created_at: Utc::now().timestamp(),
                    };
                    let title = self
                        .state
                        .active_conversation
                        .as_ref()
                        .map(|c| c.title.as_str())
                        .unwrap_or("Conversation");
                    let _ = self.storage.upsert_message(&msg, title);
                    self.state.messages.push(msg);
                }

                if status == "failed"
                    && let Some(msg) = error_message
                {
                    let code_str = error_code.unwrap_or_default();
                    if code_str.contains("usageLimitExceeded")
                        || code_str.contains("rateLimitExceeded")
                        || msg.to_lowercase().contains("usage limit")
                    {
                        self.state.usage_limit_notice = Some(UsageLimitNotice {
                            model: self.state.effective_model_display(),
                            message: msg,
                            reset_at: self
                                .state
                                .rate_limits
                                .as_ref()
                                .and_then(|r| r.primary.as_ref())
                                .and_then(|p| p.resets_at),
                            rate_limit_type: Some(code_str),
                        });
                    } else if code_str.contains("unauthorized") {
                        self.state
                            .set_auth(AuthFlowState::AuthenticationExpired(msg));
                    } else {
                        self.state.set_toast(msg, true);
                    }
                }
            }
            CodexEvent::AccountUpdated { status } => match status {
                AuthStatus::Authenticated {
                    email,
                    plan_type,
                    workspace_name,
                } => {
                    if let AuthFlowState::Authenticated {
                        email: cur_email,
                        plan_type: cur_plan,
                        workspace_name: cur_ws,
                    } = self.state.auth.clone()
                    {
                        let merged_email = email.or(cur_email);
                        let merged_plan = plan_type.or(cur_plan);
                        let merged_ws = workspace_name.or(cur_ws);
                        let missing_email = merged_email.is_none();
                        self.state.set_auth(AuthFlowState::Authenticated {
                            email: merged_email,
                            plan_type: merged_plan,
                            workspace_name: merged_ws,
                        });
                        if missing_email {
                            self.spawn_verify_account(false);
                        }
                    } else {
                        self.state.set_auth(AuthFlowState::VerifyingAuthentication);
                        self.spawn_verify_account(false);
                    }
                }
                AuthStatus::ApiKeyBlocked => {
                    self.state.set_auth(AuthFlowState::ApiKeyBlocked);
                }
                AuthStatus::Unauthenticated => {
                    if !matches!(
                        self.state.auth,
                        AuthFlowState::StartingLogin
                            | AuthFlowState::WaitingForBrowser { .. }
                            | AuthFlowState::WaitingForDeviceCode { .. }
                    ) {
                        self.state.set_auth(AuthFlowState::Unauthenticated);
                    }
                }
                AuthStatus::Expired(msg) => {
                    self.state
                        .set_auth(AuthFlowState::AuthenticationExpired(msg));
                }
                AuthStatus::RuntimeUnavailable(msg) => {
                    self.state.set_auth(AuthFlowState::RuntimeUnavailable(msg));
                }
                AuthStatus::Unknown => {}
            },
            CodexEvent::LoginCompleted { success, error, .. } => {
                self.active_login_id = None;
                if matches!(self.state.modal, Some(Modal::DeviceCodeAuth { .. })) {
                    self.state.modal = None;
                }
                if success {
                    self.state.welcome_status = None;
                    self.state.set_auth(AuthFlowState::VerifyingAuthentication);
                    self.spawn_verify_account(false);
                } else {
                    self.state.set_auth(AuthFlowState::AuthenticationError(
                        error.unwrap_or_else(|| "Sign-in was not completed.".into()),
                    ));
                }
            }
            CodexEvent::RateLimitsUpdated { rate_limits } => {
                self.state.rate_limits = Some(rate_limits);
            }
            CodexEvent::McpStatusUpdated { .. } | CodexEvent::McpOAuthCompleted { .. } => {
                if let Some(client) = &self.codex {
                    let tx = self.action_tx.clone();
                    let c = Arc::clone(client);
                    tokio::spawn(async move {
                        let list = c.mcp_server_status_list().await.unwrap_or_default();
                        let _ = tx.send(InternalAction::McpListLoaded(list));
                    });
                }
            }
            CodexEvent::ApprovalRequest(req) => {
                self.state.modal = Some(Modal::Approval(req));
            }
            CodexEvent::ThreadNameUpdated { thread_id, title } => {
                if let Some(t) = title {
                    let _ = self.storage.rename_conversation(&thread_id, &t);
                    self.reload_conversations_from_db();
                }
            }
            CodexEvent::Warning(w) => {
                self.state.set_toast(w, false);
            }
            CodexEvent::Error {
                message,
                usage_limit,
                ..
            } => {
                self.state.anim.ops.sending_message = false;
                self.state.anim.ops.generating_response = false;
                if let Some(mut ul) = usage_limit {
                    ul.model = self.state.effective_model_display();
                    self.state.usage_limit_notice = Some(ul);
                } else {
                    self.state.set_toast(message, true);
                }
            }
            CodexEvent::Disconnected(msg) => {
                self.state.anim.ops.clear_all();
                self.state.connection = ConnectionState::Error(msg.clone());
                self.state.streaming_turn_id = None;
                self.state.set_toast(msg, true);
            }
        }
    }

    fn copy_focused_or_latest(&mut self, as_markdown: bool) {
        let target = if let Some(idx) = self.state.focused_message_idx {
            self.state.messages.get(idx)
        } else {
            self.state
                .messages
                .iter()
                .rev()
                .find(|m| m.role == MessageRole::Assistant)
                .or_else(|| self.state.messages.last())
        };

        let Some(msg) = target.cloned() else {
            self.state.set_toast("No message available to copy", true);
            return;
        };
        self.copy_message_ref(&msg, as_markdown);
    }

    fn copy_message_idx(&mut self, idx: usize, as_markdown: bool) {
        let Some(msg) = self.state.messages.get(idx).cloned() else {
            return;
        };
        self.copy_message_ref(&msg, as_markdown);
    }

    fn copy_message_ref(&mut self, msg: &Message, as_markdown: bool) {
        let payload = if as_markdown {
            msg.raw_markdown.clone()
        } else {
            markdown_to_plain_text(&msg.raw_markdown)
        };

        match self.clipboard.copy_text(&payload) {
            Ok(provider) => {
                let kind = if as_markdown { "Markdown" } else { "response" };
                self.state
                    .set_toast(format!("Copied {kind} to clipboard ({provider})"), false);
            }
            Err(e) => self.state.set_toast(e.to_string(), true),
        }
    }

    fn copy_focused_code_block(&mut self) {
        let idx = self
            .state
            .focused_code_block_idx
            .unwrap_or_else(|| self.state.extracted_code_blocks.len().saturating_sub(1));
        self.copy_code_block_idx(idx);
    }

    fn copy_code_block_idx(&mut self, idx: usize) {
        let Some(block) = self.state.extracted_code_blocks.get(idx) else {
            self.state.set_toast("No code block found to copy", true);
            return;
        };
        match self.clipboard.copy_text(&block.code) {
            Ok(provider) => self.state.set_toast(
                format!(
                    "Copied code block #{} [{}] to clipboard ({provider})",
                    block.block_index, block.language
                ),
                false,
            ),
            Err(e) => self.state.set_toast(e.to_string(), true),
        }
    }

    fn import_zip_path(&mut self, path_str: &str) -> Result<(usize, usize)> {
        let limits = ImportLimits {
            max_archive_bytes: self.state.config.security.max_import_archive_mb * 1024 * 1024,
            ..ImportLimits::default()
        };
        let (batch_id, archive_name, items) =
            parse_chatgpt_export_zip(&PathBuf::from(path_str), &limits)?;
        self.storage
            .import_conversations_batch(&batch_id, &archive_name, &items)
    }

    fn reload_conversations_from_db(&mut self) {
        if let Ok(list) = self.storage.list_conversations(None, true, false, 200, 0) {
            self.state.conversations = list;
        }
    }
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return format!("{home}/{rest}");
    }
    path.to_string()
}

fn rebuild_preview(
    title: &str,
    messages: &[Message],
    selected_map: &HashMap<usize, bool>,
) -> String {
    let chosen: Vec<Message> = messages
        .iter()
        .enumerate()
        .filter(|(i, _)| *selected_map.get(i).unwrap_or(&true))
        .map(|(_, m)| m.clone())
        .collect();
    if chosen.is_empty() {
        return "(No messages selected)".into();
    }
    build_continuation_context(title, &chosen, 400)
        .chars()
        .take(360)
        .collect()
}
