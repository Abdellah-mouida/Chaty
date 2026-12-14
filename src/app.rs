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
    CodexClient, CodexEvent, LoginStartResult, McpServerRuntimeStatus, classify_item_activity,
    find_codex_executable, parse_thread_item_to_message,
};
use crate::config::{AmoledAccent, AppConfig, DcpConfig};
use crate::domain::{
    AgentActivityState, ApprovalChoice, ApprovalKind, AuthFlowState, AuthStatus, ConnectionState,
    ContextUsageState, Conversation, ConversationSource, Message, MessageRole, ModelInfo,
    PendingApproval, RateLimitInfo, TodoStatus, UsageLimitNotice, build_auto_title_prompt,
    sanitize_generated_title, should_auto_name,
};
use crate::errors::{ChatyError, Result};
use crate::history::{ImportLimits, build_continuation_context, parse_chatgpt_export_zip};
use crate::markdown::{extract_code_blocks, markdown_to_plain_text};
use crate::mcp::{
    LocalMcpServerConfig, McpConfigFile, McpTransportConfig, ServerApprovalMode, merge_mcp_view,
};
use crate::plugins::PluginRegistry;
use crate::security::{AppPaths, open_url_in_browser, validate_https_url};
use crate::storage::Storage;
use crate::theme::{ThemeManager, detect_color_depth};
use crate::ui::slash::{
    SlashCommandAction, SlashCommandLookup, filter_slash_commands, resolve_slash_command,
};
use crate::ui::state::{
    MessageActionKind, SettingsToggle, approval_default_selected, message_actions_for,
    rect_contains,
};
use crate::ui::{
    IntegrationsTab, MainFocus, Modal, PaletteAction, Screen, SettingsCategory, SidebarFilter,
    UiState, render_app,
};
use crate::workspace::{AuthzDecision, WorkspaceAction, classify_turn_intent};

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
    OpenCodeSessionsLoaded(
        std::result::Result<
            (
                Vec<crate::opencode::OpenCodeSession>,
                HashMap<String, usize>,
            ),
            String,
        >,
    ),
    OpenCodeSessionOpened {
        session: crate::opencode::OpenCodeSession,
        result: std::result::Result<Vec<Message>, String>,
    },
    McpListLoaded(Vec<McpServerRuntimeStatus>),
    AutoTitleThreadReady {
        ephemeral_thread_id: String,
        target_conv_id: String,
    },
    AutoTitleFallback {
        target_conv_id: String,
        title: String,
    },
}

struct TerminalRestoreGuard {
    _marker: (),
}

impl Drop for TerminalRestoreGuard {
    fn drop(&mut self) {
        restore_terminal_modes();
    }
}

pub fn restore_terminal_modes() {
    let _ = execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableFocusChange,
        DisableBracketedPaste
    );
    ratatui::restore();
}

fn install_panic_restore_hook() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal_modes();
            prev(info);
        }));
    });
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
    pending_title_threads: HashMap<String, (String, String)>,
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
        let mut storage = Storage::open(&paths.db_file)?;
        let default_codex_home = std::env::var("HOME")
            .map(|h| format!("{h}/.codex"))
            .unwrap_or_else(|_| ".codex".to_string());
        storage.ensure_default_account(&default_codex_home)?;
        let _ = storage.prune_old_completed_todos(7);
        let accounts = storage.list_accounts()?;
        let active_account_id = accounts
            .iter()
            .find(|a| a.is_active)
            .map(|a| a.id.clone())
            .unwrap_or_else(|| "default".to_string());
        let conversations = storage.list_conversations(None, true, false, 200, 0)?;

        let mut state = UiState::new(config, clipboard.diagnostics(), theme_mgr.list());
        state.conversations = conversations;
        if let Ok(sessions) =
            crate::opencode::discover_sessions_for_workspace(&state.workspace.root)
        {
            state.opencode_sessions = sessions;
        }
        state.accounts = accounts;
        state.active_account_id = active_account_id;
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
            pending_title_threads: HashMap::new(),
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

        let codex_home_override = self
            .state
            .accounts
            .iter()
            .find(|a| a.id == self.state.active_account_id)
            .filter(|a| !a.codex_home.is_empty())
            .map(|a| PathBuf::from(&a.codex_home));
        let tx = self.action_tx.clone();
        tokio::spawn(async move {
            let Some(codex_bin) = find_codex_executable() else {
                let _ = tx.send(InternalAction::RuntimeFailed(
                    "Codex CLI not found in PATH. Install @openai/codex to connect ChatGPT.".into(),
                ));
                return;
            };
            match CodexClient::spawn_official_with_home(
                &codex_bin,
                codex_home_override.as_deref(),
                &[],
            )
            .await
            {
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
        install_panic_restore_hook();
        let mut terminal = ratatui::init();
        self.mouse_captured = self.state.config.appearance.mouse_enabled;
        let guard = TerminalRestoreGuard { _marker: () };
        let _ = execute!(std::io::stdout(), EnableBracketedPaste, EnableFocusChange);
        if self.mouse_captured {
            let _ = execute!(std::io::stdout(), EnableMouseCapture);
        } else {
            let _ = execute!(std::io::stdout(), DisableMouseCapture);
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
                        let active_id = self.state.active_account_id.clone();
                        let _ = self.storage.sync_active_account_state(
                            &active_id,
                            &self.state.auth,
                            self.state.rate_limits.as_ref(),
                        );
                        if let Ok(accts) = self.storage.list_accounts() {
                            self.state.accounts = accts;
                        }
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
                self.state.refresh_context_estimate();
            }
            InternalAction::ModelsLoaded(Err(err)) => {
                self.state.anim.ops.loading_models = false;
                // Preserve Authenticated state; report model error separately.
                self.state.model_load_error = Some(err.clone());
                self.state
                    .set_toast(format!("Model loading error: {err}"), true);
            }
            InternalAction::RateLimitsLoaded(rl) => {
                self.apply_rate_limits(rl);
            }
            InternalAction::ThreadsLoaded(threads) => {
                self.state.anim.ops.loading_history = false;
                for t in threads {
                    let _ = self.storage.upsert_conversation(&t);
                }
                self.reload_conversations_from_db();
            }
            InternalAction::OpenCodeSessionsLoaded(Ok((sessions, counts))) => {
                self.state.loading_opencode = false;
                self.state.opencode_sessions = sessions;
                self.state.opencode_message_counts = counts;
                self.state.set_toast(
                    format!(
                        "OpenCode: {} session(s) for this workspace",
                        self.state.opencode_sessions.len()
                    ),
                    false,
                );
            }
            InternalAction::OpenCodeSessionsLoaded(Err(e)) => {
                self.state.loading_opencode = false;
                self.state
                    .set_toast(format!("OpenCode discovery failed: {e}"), true);
            }
            InternalAction::OpenCodeSessionOpened { session, result } => {
                self.state.loading_opencode = false;
                match result {
                    Ok(messages) => {
                        let conv =
                            crate::opencode::session_to_conversation(&session, messages.len());
                        let title = conv.title.clone();
                        let _ = self.storage.upsert_conversation(&conv);
                        for m in &messages {
                            let _ = self.storage.upsert_message(m, &title);
                        }
                        self.state.active_conversation = Some(conv);
                        self.state.messages = messages;
                        self.state.chat_scroll_from_bottom = 0;
                        self.state.focused_message_idx = self.state.messages.len().checked_sub(1);
                        self.state.focused_code_block_idx = None;
                        self.state.todos.clear();
                        self.state.active_command_output.clear();
                        self.state.streaming_buffer.clear();
                        self.state.streaming_reasoning.clear();
                        self.state.streaming_turn_id = None;
                        self.state.dcp_engine = crate::dcp::DcpEngine::default();
                        self.state.refresh_context_estimate();
                        self.state.set_toast(
                            "Opened OpenCode session (read-only). Continue to start a Chaty thread.",
                            false,
                        );
                    }
                    Err(e) => self
                        .state
                        .set_toast(format!("Failed to load OpenCode session: {e}"), true),
                }
            }
            InternalAction::McpListLoaded(list) => {
                self.state.anim.ops.mcp_connecting = false;
                self.runtime_mcp = list;
                self.state.mcp_servers = merge_mcp_view(&self.mcp_cfg, &self.runtime_mcp);
            }
            InternalAction::AutoTitleThreadReady {
                ephemeral_thread_id,
                target_conv_id,
            } => {
                self.pending_title_threads
                    .insert(ephemeral_thread_id, (target_conv_id, String::new()));
            }
            InternalAction::AutoTitleFallback {
                target_conv_id,
                title,
            } => {
                self.state.auto_naming_in_flight.remove(&target_conv_id);
                self.apply_auto_generated_title(&target_conv_id, &title)
                    .await;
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
                        Modal::ChangeWorkspace { path_input, .. } => path_input.push_str(&text),
                        Modal::AddAccount { label_input, .. } => label_input.push_str(&text),
                        Modal::RenameAccount { label_input, .. } => label_input.push_str(&text),
                        Modal::DcpThresholdEdit {
                            max_input,
                            min_input,
                            active_field,
                            ..
                        } => {
                            let digits: String =
                                text.chars().filter(|c| c.is_ascii_digit()).collect();
                            if *active_field == 0 {
                                max_input.push_str(&digits);
                            } else {
                                min_input.push_str(&digits);
                            }
                        }
                        _ => {}
                    }
                } else if self.state.screen == Screen::Main
                    && self.state.focus == MainFocus::Composer
                    && self.state.auth.is_authenticated()
                {
                    self.state.composer.insert_str(&text);
                    self.state.slash_dismissed = false;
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
                Modal::MessageActions {
                    message_idx,
                    selected,
                } => {
                    let count = self
                        .state
                        .messages
                        .get(*message_idx)
                        .map(|m| message_actions_for(m).len())
                        .unwrap_or(0);
                    if up {
                        *selected = selected.saturating_sub(1);
                    } else if *selected + 1 < count {
                        *selected += 1;
                    }
                }
                Modal::MessageTextPreview { scroll, .. } => {
                    if up {
                        *scroll = scroll.saturating_sub(3);
                    } else {
                        *scroll = scroll.saturating_add(3);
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
                    let len = self.state.sidebar_item_count();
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
                    self.state.settings_category = SettingsCategory::Accounts;
                    self.state.screen = Screen::Settings;
                    return;
                }
                if self
                    .state
                    .layout
                    .top_bar_quota
                    .is_some_and(|r| rect_contains(r, col, row))
                    || self
                        .state
                        .layout
                        .sidebar_quota_area
                        .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.settings_category = SettingsCategory::Quota;
                    self.state.screen = Screen::Settings;
                    return;
                }
                if self
                    .state
                    .layout
                    .top_bar_cancel_btn
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.cancel_active_operation().await;
                    return;
                }
                if self
                    .state
                    .layout
                    .top_bar_workspace
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    let path = self.state.workspace.root.to_string_lossy().to_string();
                    match self.clipboard.copy_text(&path) {
                        Ok(_) => self
                            .state
                            .set_toast(format!("Workspace path copied: {path}"), false),
                        Err(e) => self
                            .state
                            .set_toast(format!("{path} — copy failed: {e}"), true),
                    }
                    return;
                }
                if self
                    .state
                    .layout
                    .context_bar_area
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.state.settings_category = SettingsCategory::Context;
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
                        if self.state.sidebar_filter == crate::ui::SidebarFilter::OpenCode {
                            self.open_opencode_session_by_index(idx);
                            self.state.focus = MainFocus::Composer;
                        } else if let Some(conv) = self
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
                for (idx, rect) in self.state.layout.sidebar_todo_items.clone() {
                    if rect_contains(rect, col, row) {
                        self.state.todo_selected = idx;
                        self.state.modal = Some(Modal::TodoInspector { selected: idx });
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
                for (idx, rect) in self.state.layout.slash_items.clone() {
                    if rect_contains(rect, col, row) {
                        let q = self.state.composer.slash_query();
                        let normalized = format!("/{q}");
                        let matches = filter_slash_commands(&normalized);
                        if let Some(cmd) = matches.get(idx) {
                            let cmd_name = cmd.name.to_string();
                            self.state.composer.clear();
                            self.state.slash_dismissed = false;
                            self.state.slash_selected = 0;
                            self.execute_slash_command(&cmd_name).await;
                        }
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
                for (msg_idx, rect) in self.state.layout.message_rows.clone() {
                    if rect_contains(rect, col, row) {
                        self.state.focused_message_idx = Some(msg_idx);
                        self.state.focus = MainFocus::Messages;
                        self.open_message_actions(msg_idx);
                        return;
                    }
                }
                if self
                    .state
                    .layout
                    .composer_send_btn
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    if self.state.activity.is_active() {
                        self.cancel_active_operation().await;
                    } else if let Some(text) = self.state.composer.submit() {
                        self.send_or_slash(text).await;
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
                for (idx, rect) in self.state.layout.accounts_rows.clone() {
                    if rect_contains(rect, col, row) {
                        self.state.accounts_selected = idx;
                        return;
                    }
                }
                for (acc, rect) in self.state.layout.settings_accent_swatches.clone() {
                    if rect_contains(rect, col, row) {
                        if ThemeManager::is_default_theme(&self.state.config.theme) {
                            self.set_amoled_accent(acc);
                        } else {
                            self.state
                                .set_toast("Accent variants apply only to Chaty Default.", true);
                        }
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
            if !matches!(self.state.modal, Some(Modal::Approval { .. })) {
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
            if let Some(Modal::Approval { req, .. }) = self.state.modal.take() {
                self.resolve_approval_modal(req, ApprovalChoice::Decline)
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
                Some(Modal::Approval { req, selected }) => {
                    let choice = match selected {
                        0 => ApprovalChoice::AcceptOnce,
                        1 => ApprovalChoice::AcceptForSession,
                        _ => ApprovalChoice::Decline,
                    };
                    self.resolve_approval_modal(req, choice).await;
                }
                Some(Modal::ConfirmDeleteConversation { conv_id, .. }) => {
                    self.delete_conversation_confirmed(&conv_id).await;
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
                            self.state.refresh_context_estimate();
                            self.state
                                .set_toast(format!("Selected model {}", m.display_name), false);
                        }
                    }
                    Modal::MessageActions { message_idx, .. } => {
                        if let Some(msg) = self.state.messages.get(message_idx) {
                            let actions = message_actions_for(msg);
                            if let Some((kind, _)) = actions.get(idx).cloned() {
                                self.execute_message_action(message_idx, kind);
                            }
                        }
                    }
                    Modal::Approval { req, .. } => {
                        let choice = match idx {
                            0 => ApprovalChoice::AcceptOnce,
                            1 => ApprovalChoice::AcceptForSession,
                            _ => ApprovalChoice::Decline,
                        };
                        self.resolve_approval_modal(req, choice).await;
                    }
                    Modal::ThemeSelector { .. } => {
                        if let Some((id, name)) = self.state.available_themes.get(idx).cloned() {
                            self.apply_theme_selection(&id, &name);
                        }
                    }
                    Modal::AccentSelector { .. } => {
                        if let Some(&acc) = AmoledAccent::ALL.get(idx) {
                            self.set_amoled_accent(acc);
                        }
                    }
                    Modal::TodoInspector { .. } => {
                        self.toggle_todo_at(idx);
                        self.state.modal = Some(Modal::TodoInspector { selected: idx });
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
            SettingsToggle::AddAccount => {
                self.state.modal = Some(Modal::AddAccount {
                    label_input: String::new(),
                    error: None,
                });
            }
            SettingsToggle::SwitchSelectedAccount => {
                if let Some(acct) = self
                    .state
                    .accounts
                    .get(self.state.accounts_selected)
                    .cloned()
                {
                    self.switch_active_account(&acct.id).await;
                }
            }
            SettingsToggle::RenameSelectedAccount => {
                if let Some(acct) = self
                    .state
                    .accounts
                    .get(self.state.accounts_selected)
                    .cloned()
                {
                    self.state.modal = Some(Modal::RenameAccount {
                        account_id: acct.id,
                        label_input: acct.label,
                    });
                }
            }
            SettingsToggle::RemoveSelectedAccount => {
                if let Some(acct) = self
                    .state
                    .accounts
                    .get(self.state.accounts_selected)
                    .cloned()
                {
                    self.remove_account(&acct.id);
                }
            }
            SettingsToggle::OpenModels => {
                self.state.modal = Some(Modal::ModelSelector { selected: 0 });
            }
            SettingsToggle::OpenThemes => {
                self.state.modal = Some(Modal::ThemeSelector { selected: 0 });
            }
            SettingsToggle::OpenAccentSelector => {
                if ThemeManager::is_default_theme(&self.state.config.theme) {
                    let sel = AmoledAccent::ALL
                        .iter()
                        .position(|a| *a == self.state.config.appearance.amoled_accent)
                        .unwrap_or(0);
                    self.state.modal = Some(Modal::AccentSelector { selected: sel });
                } else {
                    self.state.set_toast(
                        "Accent variants are only available for Chaty Default.",
                        true,
                    );
                }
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
                self.state.set_toast(
                    format!(
                        "Mouse mode: {}",
                        self.state.config.appearance.mouse_mode_label()
                    ),
                    false,
                );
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
            SettingsToggle::RefreshQuota => {
                self.refresh_quota_now().await;
            }
            SettingsToggle::CompactContextNow => {
                self.run_dcp_compaction(true).await;
            }
            SettingsToggle::ToggleDcpEnabled => {
                self.state.config.dcp.enabled = !self.state.config.dcp.enabled;
                let _ = self.state.config.save(&self.paths.config_file);
                self.state.set_toast(
                    format!(
                        "DCP {}",
                        if self.state.config.dcp.enabled {
                            "enabled"
                        } else {
                            "disabled"
                        }
                    ),
                    false,
                );
            }
            SettingsToggle::ToggleDcpAutoCompress => {
                self.state.config.dcp.auto_compress = !self.state.config.dcp.auto_compress;
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::CycleDcpStrategy => {
                let next = self.state.config.dcp.strategy.next();
                self.state.config.dcp.strategy = next;
                let _ = self.state.config.save(&self.paths.config_file);
                self.state
                    .set_toast(format!("DCP strategy: {}", next.label()), false);
            }
            SettingsToggle::ToggleDcpNotifications => {
                self.state.config.dcp.show_notifications =
                    !self.state.config.dcp.show_notifications;
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::EditDcpThresholds => {
                self.state.modal = Some(Modal::DcpThresholdEdit {
                    max_input: self.state.config.dcp.max_context_threshold.to_string(),
                    min_input: self.state.config.dcp.min_context_threshold.to_string(),
                    active_field: 0,
                    error: None,
                });
            }
            SettingsToggle::ResetDcpDefaults => {
                self.state.config.dcp = DcpConfig::default();
                let _ = self.state.config.save(&self.paths.config_file);
                self.state
                    .set_toast("DCP settings reset to defaults", false);
            }
            SettingsToggle::ChangeWorkspace => {
                self.state.modal = Some(Modal::ChangeWorkspace {
                    path_input: self.state.workspace.root.to_string_lossy().to_string(),
                    error: None,
                });
            }
            SettingsToggle::CycleExecutionMode => {
                let next = self.state.config.workspace.execution_mode.next();
                self.state.config.workspace.execution_mode = next;
                let _ = self.state.config.save(&self.paths.config_file);
                self.state
                    .set_toast(format!("Execution mode: {}", next.label()), false);
            }
            SettingsToggle::CyclePermRead => {
                let next = self.state.config.workspace.read_files.next();
                self.state.config.workspace.read_files = next;
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::CyclePermCreate => {
                let next = self.state.config.workspace.create_files.next();
                self.state.config.workspace.create_files = next;
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::CyclePermWrite => {
                let next = self.state.config.workspace.write_files.next();
                self.state.config.workspace.write_files = next;
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::CyclePermModify => {
                let next = self.state.config.workspace.modify_files.next();
                self.state.config.workspace.modify_files = next;
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::CyclePermCommands => {
                let next = self.state.config.workspace.execute_commands.next();
                self.state.config.workspace.execute_commands = next;
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::CyclePermExternal => {
                let next = self.state.config.workspace.external_paths.next();
                self.state.config.workspace.external_paths = next;
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::CyclePermMcp => {
                let next = self.state.config.workspace.mcp_tools.next();
                self.state.config.workspace.mcp_tools = next;
                let _ = self.state.config.save(&self.paths.config_file);
            }
            SettingsToggle::ToggleAutoNaming => {
                self.state.config.auto_name_conversations =
                    !self.state.config.auto_name_conversations;
                let _ = self.state.config.save(&self.paths.config_file);
            }
        }
    }

    pub fn set_amoled_accent(&mut self, accent: AmoledAccent) {
        if !ThemeManager::is_default_theme(&self.state.config.theme) {
            self.state.set_toast(
                "Accent variants are only available for Chaty Default.",
                true,
            );
            return;
        }
        self.state.config.appearance.amoled_accent = accent;
        let _ = self.state.config.save(&self.paths.config_file);
        self.state
            .set_toast(format!("Chaty Default accent: {}", accent.label()), false);
    }

    pub fn apply_theme_selection(&mut self, id: &str, name: &str) {
        self.state.config.theme = id.to_string();
        let _ = self.state.config.save(&self.paths.config_file);
        if ThemeManager::is_default_theme(id) {
            let sel = AmoledAccent::ALL
                .iter()
                .position(|a| *a == self.state.config.appearance.amoled_accent)
                .unwrap_or(0);
            self.state.modal = Some(Modal::AccentSelector { selected: sel });
            self.state
                .set_toast("Chaty Default selected — choose an accent", false);
        } else {
            self.state.set_toast(format!("Theme: {name}"), false);
        }
    }

    async fn resolve_approval_modal(&mut self, req: PendingApproval, choice: ApprovalChoice) {
        if let Some(client) = &self.codex {
            let _ = client
                .respond_approval(req.rpc_id.clone(), &req.kind, choice)
                .await;
        }
        if choice == ApprovalChoice::AcceptForSession {
            match &req.kind {
                ApprovalKind::CommandExecution { .. } => {
                    self.state
                        .workspace
                        .grant_for_session(WorkspaceAction::ExecuteCommand);
                }
                ApprovalKind::FileChange { .. } => {
                    self.state
                        .workspace
                        .grant_for_session(WorkspaceAction::ModifyFile);
                }
                ApprovalKind::Permissions { .. } => {
                    self.state
                        .workspace
                        .grant_for_session(WorkspaceAction::ExternalPath);
                }
                ApprovalKind::McpElicitation { .. } | ApprovalKind::UserInput { .. } => {
                    self.state
                        .workspace
                        .grant_for_session(WorkspaceAction::McpTool);
                }
            }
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
                    self.state.slash_dismissed = false;
                    return;
                }
                KeyCode::Char('x') => {
                    self.cancel_active_operation().await;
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
            if self.state.focus == MainFocus::Composer
                && self.state.composer.is_slash_mode()
                && !self.state.slash_dismissed
            {
                self.state.slash_dismissed = true;
            } else if self.state.activity.is_active() || self.state.streaming_turn_id.is_some() {
                self.cancel_active_operation().await;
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
                let slash_active =
                    self.state.composer.is_slash_mode() && !self.state.slash_dismissed;
                if slash_active {
                    let q = format!("/{}", self.state.composer.slash_query());
                    let matches = filter_slash_commands(&q);
                    match key.code {
                        KeyCode::Up if !matches.is_empty() => {
                            self.state.slash_selected = self.state.slash_selected.saturating_sub(1);
                            return;
                        }
                        KeyCode::Down if !matches.is_empty() => {
                            if self.state.slash_selected + 1 < matches.len() {
                                self.state.slash_selected += 1;
                            }
                            return;
                        }
                        KeyCode::Tab if !matches.is_empty() => {
                            let idx = self.state.slash_selected.min(matches.len() - 1);
                            self.state.composer.set_text(matches[idx].name);
                            return;
                        }
                        _ => {}
                    }
                }

                if key.code == KeyCode::Enter {
                    if key.modifiers.contains(KeyModifiers::SHIFT)
                        || key.modifiers.contains(KeyModifiers::ALT)
                    {
                        self.state.composer.insert_newline();
                    } else if let Some(text) = self.state.composer.submit() {
                        if text.trim_start().starts_with('/') {
                            let trimmed = text.trim();
                            let mut cmd_to_run = trimmed.to_string();
                            if !trimmed.contains(' ') && !self.state.slash_dismissed {
                                let matches = filter_slash_commands(trimmed);
                                if !matches.is_empty() && !matches.iter().any(|c| c.name == trimmed)
                                {
                                    let idx = self.state.slash_selected.min(matches.len() - 1);
                                    cmd_to_run = matches[idx].name.to_string();
                                }
                            }
                            self.state.slash_dismissed = false;
                            self.state.slash_selected = 0;
                            self.execute_slash_command(&cmd_to_run).await;
                        } else {
                            self.state.slash_dismissed = false;
                            self.send_user_message(text).await;
                        }
                    }
                    return;
                }
                match key.code {
                    KeyCode::Char(c) if !ctrl => {
                        self.state.composer.insert_char(c);
                        self.state.slash_dismissed = false;
                        self.state.slash_selected = 0;
                    }
                    KeyCode::Backspace => {
                        self.state.composer.backspace();
                        self.state.slash_dismissed = false;
                        self.state.slash_selected = 0;
                    }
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
                let len = self.state.sidebar_item_count();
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
                            SidebarFilter::OpenCode => SidebarFilter::Recents,
                            SidebarFilter::Imported => SidebarFilter::OpenCode,
                            SidebarFilter::Bookmarks => SidebarFilter::Imported,
                            SidebarFilter::Archived => SidebarFilter::Bookmarks,
                        };
                        self.state.sidebar_selected = 0;
                        if self.state.sidebar_filter == SidebarFilter::OpenCode
                            && self.state.opencode_sessions.is_empty()
                        {
                            self.refresh_opencode_sessions();
                        }
                    }
                    KeyCode::Right => {
                        self.state.sidebar_filter = match self.state.sidebar_filter {
                            SidebarFilter::Recents => SidebarFilter::OpenCode,
                            SidebarFilter::OpenCode => SidebarFilter::Imported,
                            SidebarFilter::Imported => SidebarFilter::Bookmarks,
                            SidebarFilter::Bookmarks => SidebarFilter::Archived,
                            SidebarFilter::Archived => SidebarFilter::Recents,
                        };
                        self.state.sidebar_selected = 0;
                        if self.state.sidebar_filter == SidebarFilter::OpenCode
                            && self.state.opencode_sessions.is_empty()
                        {
                            self.refresh_opencode_sessions();
                        }
                    }
                    KeyCode::Enter => {
                        if self.state.sidebar_filter == SidebarFilter::OpenCode {
                            self.open_opencode_session_by_index(self.state.sidebar_selected);
                            self.state.focus = MainFocus::Composer;
                        } else if let Some(conv) = self
                            .state
                            .filtered_conversations()
                            .get(self.state.sidebar_selected)
                            .map(|c| (*c).clone())
                        {
                            self.open_conversation(conv).await;
                            self.state.focus = MainFocus::Composer;
                        }
                    }
                    KeyCode::Char('F') | KeyCode::Char('f') => {
                        if self.state.sidebar_filter == SidebarFilter::OpenCode {
                            self.refresh_opencode_sessions();
                        }
                    }
                    KeyCode::Char('c') => {
                        if self.state.sidebar_filter == SidebarFilter::OpenCode {
                            self.state.focus = MainFocus::Composer;
                            self.state.set_toast(
                                "Type your request to continue the selected OpenCode session in a new Chaty thread.",
                                false,
                            );
                        }
                    }
                    KeyCode::Char('i') => {
                        if self.state.sidebar_filter == SidebarFilter::OpenCode {
                            if let Some(s) = self
                                .state
                                .opencode_sessions
                                .get(self.state.sidebar_selected)
                            {
                                let count = self
                                    .state
                                    .opencode_message_counts
                                    .get(&s.id)
                                    .copied()
                                    .unwrap_or(0);
                                self.state.set_toast(
                                    format!(
                                        "OpenCode · {} · id={} · project={} · updated={} · msgs={}",
                                        s.title, s.id, s.project_id, s.updated_at, count
                                    ),
                                    false,
                                );
                            }
                        } else {
                            self.state.screen = Screen::Integrations;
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
                    KeyCode::Enter | KeyCode::Char(' ') => self.open_message_actions(cur),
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
            KeyCode::Char('1') if self.state.settings_category == SettingsCategory::Accounts => {
                self.execute_settings_toggle(SettingsToggle::SignInBrowser)
                    .await;
            }
            KeyCode::Char('2') if self.state.settings_category == SettingsCategory::Accounts => {
                self.execute_settings_toggle(SettingsToggle::SignInDevice)
                    .await;
            }
            KeyCode::Char('a') if self.state.settings_category == SettingsCategory::Accounts => {
                self.execute_settings_toggle(SettingsToggle::AddAccount)
                    .await;
            }
            KeyCode::Char('s') | KeyCode::Enter
                if self.state.settings_category == SettingsCategory::Accounts =>
            {
                self.execute_settings_toggle(SettingsToggle::SwitchSelectedAccount)
                    .await;
            }
            KeyCode::Char('r') if self.state.settings_category == SettingsCategory::Accounts => {
                self.execute_settings_toggle(SettingsToggle::RenameSelectedAccount)
                    .await;
            }
            KeyCode::Char('x') if self.state.settings_category == SettingsCategory::Accounts => {
                self.execute_settings_toggle(SettingsToggle::RemoveSelectedAccount)
                    .await;
            }
            KeyCode::Char('l') if self.state.settings_category == SettingsCategory::Accounts => {
                self.logout().await;
            }
            KeyCode::Left if self.state.settings_category == SettingsCategory::Accounts => {
                self.state.accounts_selected = self.state.accounts_selected.saturating_sub(1);
            }
            KeyCode::Right if self.state.settings_category == SettingsCategory::Accounts => {
                if self.state.accounts_selected + 1 < self.state.accounts.len() {
                    self.state.accounts_selected += 1;
                }
            }
            KeyCode::Char('r') if self.state.settings_category == SettingsCategory::Quota => {
                self.refresh_quota_now().await;
            }
            KeyCode::Char('i') if self.state.settings_category == SettingsCategory::General => {
                self.execute_settings_toggle(SettingsToggle::ImportArchive)
                    .await;
            }
            KeyCode::Char('n') if self.state.settings_category == SettingsCategory::General => {
                self.execute_settings_toggle(SettingsToggle::ToggleAutoNaming)
                    .await;
            }
            KeyCode::Char('1')
                if self.state.settings_category == SettingsCategory::Appearance
                    && ThemeManager::is_default_theme(&self.state.config.theme) =>
            {
                self.set_amoled_accent(AmoledAccent::Blue);
            }
            KeyCode::Char('2')
                if self.state.settings_category == SettingsCategory::Appearance
                    && ThemeManager::is_default_theme(&self.state.config.theme) =>
            {
                self.set_amoled_accent(AmoledAccent::Orange);
            }
            KeyCode::Char('3')
                if self.state.settings_category == SettingsCategory::Appearance
                    && ThemeManager::is_default_theme(&self.state.config.theme) =>
            {
                self.set_amoled_accent(AmoledAccent::Pink);
            }
            KeyCode::Char('4')
                if self.state.settings_category == SettingsCategory::Appearance
                    && ThemeManager::is_default_theme(&self.state.config.theme) =>
            {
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
            KeyCode::Char('m')
                if matches!(
                    self.state.settings_category,
                    SettingsCategory::Appearance | SettingsCategory::KeyboardAndMouse
                ) =>
            {
                self.execute_settings_toggle(SettingsToggle::ToggleMouse)
                    .await;
            }
            KeyCode::Char('c') if self.state.settings_category == SettingsCategory::Context => {
                self.run_dcp_compaction(true).await;
            }
            KeyCode::Char('e') if self.state.settings_category == SettingsCategory::Dcp => {
                self.execute_settings_toggle(SettingsToggle::ToggleDcpEnabled)
                    .await;
            }
            KeyCode::Char('a') if self.state.settings_category == SettingsCategory::Dcp => {
                self.execute_settings_toggle(SettingsToggle::ToggleDcpAutoCompress)
                    .await;
            }
            KeyCode::Char('s') if self.state.settings_category == SettingsCategory::Dcp => {
                self.execute_settings_toggle(SettingsToggle::CycleDcpStrategy)
                    .await;
            }
            KeyCode::Char('t') if self.state.settings_category == SettingsCategory::Dcp => {
                self.execute_settings_toggle(SettingsToggle::EditDcpThresholds)
                    .await;
            }
            KeyCode::Char('n') if self.state.settings_category == SettingsCategory::Dcp => {
                self.execute_settings_toggle(SettingsToggle::ToggleDcpNotifications)
                    .await;
            }
            KeyCode::Char('x') if self.state.settings_category == SettingsCategory::Dcp => {
                self.execute_settings_toggle(SettingsToggle::ResetDcpDefaults)
                    .await;
            }
            KeyCode::Char('c') if self.state.settings_category == SettingsCategory::Dcp => {
                self.run_dcp_compaction(true).await;
            }
            KeyCode::Char('w') if self.state.settings_category == SettingsCategory::Workspace => {
                self.execute_settings_toggle(SettingsToggle::ChangeWorkspace)
                    .await;
            }
            KeyCode::Char('m') if self.state.settings_category == SettingsCategory::Workspace => {
                self.execute_settings_toggle(SettingsToggle::CycleExecutionMode)
                    .await;
            }
            KeyCode::Char('1')
                if matches!(
                    self.state.settings_category,
                    SettingsCategory::Workspace | SettingsCategory::AgentPermissions
                ) =>
            {
                self.execute_settings_toggle(SettingsToggle::CyclePermRead)
                    .await;
            }
            KeyCode::Char('2')
                if matches!(
                    self.state.settings_category,
                    SettingsCategory::Workspace | SettingsCategory::AgentPermissions
                ) =>
            {
                self.execute_settings_toggle(SettingsToggle::CyclePermCreate)
                    .await;
            }
            KeyCode::Char('3')
                if matches!(
                    self.state.settings_category,
                    SettingsCategory::Workspace | SettingsCategory::AgentPermissions
                ) =>
            {
                self.execute_settings_toggle(SettingsToggle::CyclePermWrite)
                    .await;
            }
            KeyCode::Char('4')
                if matches!(
                    self.state.settings_category,
                    SettingsCategory::Workspace | SettingsCategory::AgentPermissions
                ) =>
            {
                self.execute_settings_toggle(SettingsToggle::CyclePermModify)
                    .await;
            }
            KeyCode::Char('5')
                if matches!(
                    self.state.settings_category,
                    SettingsCategory::Workspace | SettingsCategory::AgentPermissions
                ) =>
            {
                self.execute_settings_toggle(SettingsToggle::CyclePermCommands)
                    .await;
            }
            KeyCode::Char('6')
                if matches!(
                    self.state.settings_category,
                    SettingsCategory::Workspace | SettingsCategory::AgentPermissions
                ) =>
            {
                self.execute_settings_toggle(SettingsToggle::CyclePermExternal)
                    .await;
            }
            KeyCode::Char('7')
                if self.state.settings_category == SettingsCategory::AgentPermissions =>
            {
                self.execute_settings_toggle(SettingsToggle::CyclePermMcp)
                    .await;
            }
            KeyCode::Enter => match self.state.settings_category {
                SettingsCategory::Models => {
                    self.state.modal = Some(Modal::ModelSelector { selected: 0 });
                }
                SettingsCategory::Appearance => {
                    self.state.modal = Some(Modal::ThemeSelector { selected: 0 });
                }
                SettingsCategory::Mcp => {
                    self.state.screen = Screen::Integrations;
                }
                SettingsCategory::Workspace => {
                    self.execute_settings_toggle(SettingsToggle::ChangeWorkspace)
                        .await;
                }
                SettingsCategory::Dcp => {
                    self.execute_settings_toggle(SettingsToggle::EditDcpThresholds)
                        .await;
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
                        self.state.refresh_context_estimate();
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
                        self.apply_theme_selection(&id, &name);
                    }
                }
                _ => self.state.modal = Some(Modal::ThemeSelector { selected }),
            },
            Modal::AccentSelector { mut selected } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Up | KeyCode::Left => {
                    selected = selected.saturating_sub(1);
                    self.state.modal = Some(Modal::AccentSelector { selected });
                }
                KeyCode::Down | KeyCode::Right => {
                    if selected + 1 < AmoledAccent::ALL.len() {
                        selected += 1;
                    }
                    self.state.modal = Some(Modal::AccentSelector { selected });
                }
                KeyCode::Char('1') => self.set_amoled_accent(AmoledAccent::Blue),
                KeyCode::Char('2') => self.set_amoled_accent(AmoledAccent::Orange),
                KeyCode::Char('3') => self.set_amoled_accent(AmoledAccent::Pink),
                KeyCode::Char('4') => self.set_amoled_accent(AmoledAccent::Green),
                KeyCode::Enter => {
                    if let Some(&acc) = AmoledAccent::ALL.get(selected) {
                        self.set_amoled_accent(acc);
                    }
                }
                _ => self.state.modal = Some(Modal::AccentSelector { selected }),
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
            Modal::Approval { req, mut selected } => {
                let decision = match key.code {
                    KeyCode::Up | KeyCode::Left | KeyCode::Char('k') => {
                        selected = selected.saturating_sub(1);
                        self.state.modal = Some(Modal::Approval { req, selected });
                        return;
                    }
                    KeyCode::Down | KeyCode::Right | KeyCode::Char('j') => {
                        if selected < 3 {
                            selected += 1;
                        }
                        self.state.modal = Some(Modal::Approval { req, selected });
                        return;
                    }
                    KeyCode::Enter => match selected {
                        0 => Some(ApprovalChoice::AcceptOnce),
                        1 => Some(ApprovalChoice::AcceptForSession),
                        _ => Some(ApprovalChoice::Decline),
                    },
                    KeyCode::Char('y') | KeyCode::Char('Y') => Some(ApprovalChoice::AcceptOnce),
                    KeyCode::Char('s') | KeyCode::Char('S') => {
                        Some(ApprovalChoice::AcceptForSession)
                    }
                    KeyCode::Char('n')
                    | KeyCode::Char('N')
                    | KeyCode::Char('c')
                    | KeyCode::Char('C')
                    | KeyCode::Esc => Some(ApprovalChoice::Decline),
                    _ => None,
                };
                if let Some(choice) = decision {
                    self.resolve_approval_modal(req, choice).await;
                } else {
                    self.state.modal = Some(Modal::Approval { req, selected });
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
                        let _ = self
                            .storage
                            .rename_conversation_with_flags(&conv_id, &clean, true, true);
                        if let Some(client) = &self.codex {
                            let _ = client.thread_name_set(&conv_id, &clean).await;
                        }
                        self.reload_conversations_from_db();
                        if let Some(active) = &mut self.state.active_conversation
                            && active.id == conv_id
                        {
                            active.title = clean;
                            active.title_manual = true;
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
            Modal::MessageActions {
                message_idx,
                mut selected,
            } => {
                let actions = self
                    .state
                    .messages
                    .get(message_idx)
                    .map(message_actions_for)
                    .unwrap_or_default();
                match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Up | KeyCode::Char('k') => {
                        selected = selected.saturating_sub(1);
                        self.state.modal = Some(Modal::MessageActions {
                            message_idx,
                            selected,
                        });
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if selected + 1 < actions.len() {
                            selected += 1;
                        }
                        self.state.modal = Some(Modal::MessageActions {
                            message_idx,
                            selected,
                        });
                    }
                    KeyCode::Enter => {
                        if let Some((kind, _)) = actions.get(selected).cloned() {
                            self.execute_message_action(message_idx, kind);
                        }
                    }
                    _ => {
                        self.state.modal = Some(Modal::MessageActions {
                            message_idx,
                            selected,
                        });
                    }
                }
            }
            Modal::MessageTextPreview {
                message_idx,
                mut scroll,
            } => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {}
                KeyCode::Up | KeyCode::Char('k') => {
                    scroll = scroll.saturating_sub(1);
                    self.state.modal = Some(Modal::MessageTextPreview {
                        message_idx,
                        scroll,
                    });
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    scroll = scroll.saturating_add(1);
                    self.state.modal = Some(Modal::MessageTextPreview {
                        message_idx,
                        scroll,
                    });
                }
                KeyCode::PageUp => {
                    scroll = scroll.saturating_sub(10);
                    self.state.modal = Some(Modal::MessageTextPreview {
                        message_idx,
                        scroll,
                    });
                }
                KeyCode::PageDown => {
                    scroll = scroll.saturating_add(10);
                    self.state.modal = Some(Modal::MessageTextPreview {
                        message_idx,
                        scroll,
                    });
                }
                KeyCode::Char('c') | KeyCode::Char('y') => {
                    if let Some(msg) = self.state.messages.get(message_idx) {
                        match self.clipboard.copy_text(&msg.raw_markdown) {
                            Ok(_) => self.state.set_toast("✓ Message copied", false),
                            Err(e) => self.state.set_toast(e.to_string(), true),
                        }
                    }
                }
                _ => {
                    self.state.modal = Some(Modal::MessageTextPreview {
                        message_idx,
                        scroll,
                    });
                }
            },
            Modal::ChangeWorkspace { mut path_input, .. } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let expanded = expand_tilde(path_input.trim());
                    match self
                        .state
                        .workspace
                        .set_workspace(&PathBuf::from(&expanded))
                    {
                        Ok(()) => {
                            self.state.set_toast(
                                format!("Workspace: {}", self.state.workspace.root.display()),
                                false,
                            );
                        }
                        Err(e) => {
                            self.state.modal = Some(Modal::ChangeWorkspace {
                                path_input,
                                error: Some(e.to_string()),
                            });
                        }
                    }
                }
                KeyCode::Backspace => {
                    path_input.pop();
                    self.state.modal = Some(Modal::ChangeWorkspace {
                        path_input,
                        error: None,
                    });
                }
                KeyCode::Char(c) => {
                    path_input.push(c);
                    self.state.modal = Some(Modal::ChangeWorkspace {
                        path_input,
                        error: None,
                    });
                }
                _ => {
                    self.state.modal = Some(Modal::ChangeWorkspace {
                        path_input,
                        error: None,
                    });
                }
            },
            Modal::DcpThresholdEdit {
                mut max_input,
                mut min_input,
                mut active_field,
                ..
            } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Tab | KeyCode::Up | KeyCode::Down => {
                    active_field = if active_field == 0 { 1 } else { 0 };
                    self.state.modal = Some(Modal::DcpThresholdEdit {
                        max_input,
                        min_input,
                        active_field,
                        error: None,
                    });
                }
                KeyCode::Enter => {
                    let parsed_max = max_input.trim().parse::<u64>();
                    let parsed_min = min_input.trim().parse::<u64>();
                    match (parsed_max, parsed_min) {
                        (Ok(max_v), Ok(min_v)) => {
                            let mut next = self.state.config.dcp.clone();
                            next.max_context_threshold = max_v;
                            next.min_context_threshold = min_v;
                            let cap = self
                                .state
                                .active_model_context_window()
                                .and_then(|v| u64::try_from(v).ok());
                            if let Err(e) = next.validate(cap) {
                                self.state.modal = Some(Modal::DcpThresholdEdit {
                                    max_input,
                                    min_input,
                                    active_field,
                                    error: Some(e.to_string()),
                                });
                            } else {
                                self.state.config.dcp = next;
                                let _ = self.state.config.save(&self.paths.config_file);
                                self.state.set_toast(
                                    format!("DCP thresholds updated: {min_v} – {max_v}"),
                                    false,
                                );
                            }
                        }
                        _ => {
                            self.state.modal = Some(Modal::DcpThresholdEdit {
                                max_input,
                                min_input,
                                active_field,
                                error: Some("Enter valid positive integers.".into()),
                            });
                        }
                    }
                }
                KeyCode::Backspace => {
                    if active_field == 0 {
                        max_input.pop();
                    } else {
                        min_input.pop();
                    }
                    self.state.modal = Some(Modal::DcpThresholdEdit {
                        max_input,
                        min_input,
                        active_field,
                        error: None,
                    });
                }
                KeyCode::Char(c) if c.is_ascii_digit() => {
                    if active_field == 0 {
                        max_input.push(c);
                    } else {
                        min_input.push(c);
                    }
                    self.state.modal = Some(Modal::DcpThresholdEdit {
                        max_input,
                        min_input,
                        active_field,
                        error: None,
                    });
                }
                _ => {
                    self.state.modal = Some(Modal::DcpThresholdEdit {
                        max_input,
                        min_input,
                        active_field,
                        error: None,
                    });
                }
            },
            Modal::ConfirmDeleteConversation {
                conv_id,
                title,
                mut selected,
            } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Left | KeyCode::Up | KeyCode::Char('h') => {
                    selected = 0;
                    self.state.modal = Some(Modal::ConfirmDeleteConversation {
                        conv_id,
                        title,
                        selected,
                    });
                }
                KeyCode::Right | KeyCode::Down | KeyCode::Char('l') | KeyCode::Tab => {
                    selected = 1;
                    self.state.modal = Some(Modal::ConfirmDeleteConversation {
                        conv_id,
                        title,
                        selected,
                    });
                }
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.delete_conversation_confirmed(&conv_id).await;
                }
                KeyCode::Char('n') | KeyCode::Char('N') => {}
                KeyCode::Enter => {
                    if selected == 0 {
                        self.delete_conversation_confirmed(&conv_id).await;
                    }
                }
                _ => {
                    self.state.modal = Some(Modal::ConfirmDeleteConversation {
                        conv_id,
                        title,
                        selected,
                    });
                }
            },
            Modal::TodoInspector { mut selected } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Up | KeyCode::Char('k') => {
                    selected = selected.saturating_sub(1);
                    self.state.todo_selected = selected;
                    self.state.modal = Some(Modal::TodoInspector { selected });
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if selected + 1 < self.state.todos.len() {
                        selected += 1;
                    }
                    self.state.todo_selected = selected;
                    self.state.modal = Some(Modal::TodoInspector { selected });
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    self.toggle_todo_at(selected);
                    self.state.modal = Some(Modal::TodoInspector { selected });
                }
                _ => {
                    self.state.modal = Some(Modal::TodoInspector { selected });
                }
            },
            Modal::AddAccount {
                mut label_input, ..
            } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let clean = label_input.trim().to_string();
                    if clean.is_empty() {
                        self.state.modal = Some(Modal::AddAccount {
                            label_input,
                            error: Some("Account label cannot be empty.".into()),
                        });
                    } else {
                        self.create_new_account(&clean).await;
                    }
                }
                KeyCode::Backspace => {
                    label_input.pop();
                    self.state.modal = Some(Modal::AddAccount {
                        label_input,
                        error: None,
                    });
                }
                KeyCode::Char(c) => {
                    label_input.push(c);
                    self.state.modal = Some(Modal::AddAccount {
                        label_input,
                        error: None,
                    });
                }
                _ => {
                    self.state.modal = Some(Modal::AddAccount {
                        label_input,
                        error: None,
                    });
                }
            },
            Modal::RenameAccount {
                account_id,
                mut label_input,
            } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let clean = label_input.trim().to_string();
                    if !clean.is_empty() {
                        self.rename_account(&account_id, &clean);
                    }
                }
                KeyCode::Backspace => {
                    label_input.pop();
                    self.state.modal = Some(Modal::RenameAccount {
                        account_id,
                        label_input,
                    });
                }
                KeyCode::Char(c) => {
                    label_input.push(c);
                    self.state.modal = Some(Modal::RenameAccount {
                        account_id,
                        label_input,
                    });
                }
                _ => {
                    self.state.modal = Some(Modal::RenameAccount {
                        account_id,
                        label_input,
                    });
                }
            },
        }
    }

    async fn execute_palette_action(&mut self, action: PaletteAction) {
        match action {
            PaletteAction::NewChat => self.new_chat().await,
            PaletteAction::RenameChat => {
                if let Some(conv) = &self.state.active_conversation {
                    self.state.modal = Some(Modal::RenameConversation {
                        conv_id: conv.id.clone(),
                        title_input: conv.title.clone(),
                    });
                } else {
                    self.state
                        .set_toast("Open or start a conversation first to rename it.", true);
                }
            }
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
            PaletteAction::RefreshQuota => self.refresh_quota_now().await,
            PaletteAction::RefreshOpenCode => {
                self.refresh_opencode_sessions();
                self.state.sidebar_filter = crate::ui::SidebarFilter::OpenCode;
                self.state.sidebar_selected = 0;
                self.state.focus = crate::ui::MainFocus::Sidebar;
            }
            PaletteAction::CompactContext => self.run_dcp_compaction(true).await,
            PaletteAction::ToggleExecutionMode => {
                let next = self.state.config.workspace.execution_mode.next();
                self.state.config.workspace.execution_mode = next;
                let _ = self.state.config.save(&self.paths.config_file);
                self.state
                    .set_toast(format!("Execution mode: {}", next.label()), false);
            }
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
        self.state.todos.clear();
        self.state.todo_selected = 0;
        self.state.streaming_buffer.clear();
        self.state.streaming_reasoning.clear();
        self.state.active_command_output.clear();
        self.state.streaming_turn_id = None;
        self.state.activity = AgentActivityState::Idle;
        self.state.cancelling = false;
        self.state.anim.ops.generating_response = false;
        self.state.anim.ops.sending_message = false;
        self.state.anim.ops.compacting_context = false;
        self.state.usage_limit_notice = None;
        self.state.focused_message_idx = None;
        self.state.focused_code_block_idx = None;
        self.state.chat_scroll_from_bottom = 0;
        self.state.context_usage = ContextUsageState::default();
        self.state.refresh_context_estimate();
        self.state.focus = MainFocus::Composer;
    }

    async fn open_conversation(&mut self, conv: Conversation) {
        let id = conv.id.clone();
        let source = conv.source;
        self.state.active_conversation = Some(conv);
        self.state.messages = self.storage.get_messages(&id).unwrap_or_default();
        self.state.todos = self.storage.list_todos(&id).unwrap_or_default();
        self.state.todo_selected = 0;
        self.state.activity = AgentActivityState::Idle;
        self.state.cancelling = false;
        self.state.focused_message_idx = None;
        self.state.focused_code_block_idx = None;
        self.state.chat_scroll_from_bottom = 0;
        self.state.context_usage = ContextUsageState::default();
        self.state.refresh_context_estimate();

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

        self.state.refresh_context_estimate();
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

        if let Some(conv) = self.state.active_conversation.clone()
            && conv.source == ConversationSource::Imported
        {
            if conv.provider.as_deref() == Some("opencode") {
                // Safe continuation: summarize imported OpenCode messages into a new Chaty/Codex thread.
                let source_title = conv.title.clone();
                let source_id = conv.id.clone();
                let chosen = self.state.messages.clone();
                if chosen.is_empty() {
                    self.state.composer.set_text(&text);
                    self.state
                        .set_toast("OpenCode session has no importable messages.", true);
                    return;
                }
                let ctx =
                    crate::history::build_continuation_context(&source_title, &chosen, 16_000);
                let prompt = format!(
                    "Continue this imported OpenCode session in Chaty. The original OpenCode session is read-only and was not resumed.\n\n{ctx}\n\nUser request:\n{text}"
                );
                self.continue_in_new_thread(&source_id, &source_title, prompt)
                    .await;
                return;
            }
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
        self.state.activity = AgentActivityState::Thinking;
        self.state.cancelling = false;
        self.state.active_command_output.clear();

        let cwd = self.state.workspace.root.to_string_lossy().to_string();
        let intent = classify_turn_intent(&text, &self.state.config.workspace);
        self.state.last_turn_intent = Some(intent.clone());
        let (effective_approval, effective_sandbox) = self
            .state
            .workspace
            .codex_runtime_policy(&self.state.config.workspace, intent.mode);
        let turn_payload =
            if intent.include_workspace_context && self.state.active_conversation.is_none() {
                format!(
                    "{}\n\nUser request:\n{}",
                    self.state
                        .workspace
                        .build_workspace_system_note(&self.state.config.workspace),
                    text
                )
            } else {
                text.clone()
            };

        let conv = if let Some(c) = self.state.active_conversation.clone() {
            c
        } else {
            match client
                .thread_start(
                    self.state.selected_model.as_deref(),
                    &cwd,
                    effective_approval,
                    effective_sandbox,
                )
                .await
            {
                Ok(mut c) => {
                    let preview: String = text
                        .lines()
                        .next()
                        .unwrap_or("New chat")
                        .chars()
                        .take(52)
                        .collect();
                    c.title = if preview.trim().is_empty() {
                        "New chat".to_string()
                    } else {
                        preview
                    };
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
            model: None,
            tool_name: None,
            tool_server: None,
            tool_status: None,
            mcp_app_uri: None,
            created_at: Utc::now().timestamp(),
        };

        match client
            .turn_start(
                &conv.id,
                &turn_payload,
                self.state.selected_model.as_deref(),
                Some(effective_approval),
            )
            .await
        {
            Ok(turn_id) => {
                self.state.anim.ops.sending_message = false;
                self.state.anim.ops.generating_response = true;
                self.state.activity = AgentActivityState::Thinking;
                let _ = self.storage.upsert_message(&user_msg, &conv.title);
                self.state.messages.push(user_msg);
                self.state.refresh_context_estimate();
                self.state.streaming_turn_id = Some(turn_id);
                self.state.streaming_buffer.clear();
                self.state.streaming_reasoning.clear();
                self.state.chat_scroll_from_bottom = 0;
            }
            Err(e) => {
                self.state.anim.ops.sending_message = false;
                self.state.anim.ops.generating_response = false;
                self.state.activity = AgentActivityState::Failed;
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
        let cwd = self.state.workspace.root.to_string_lossy().to_string();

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
            CodexEvent::TurnStarted {
                thread_id, turn_id, ..
            } => {
                if !self.pending_title_threads.contains_key(&thread_id) {
                    self.state.streaming_turn_id = Some(turn_id);
                    self.state.anim.ops.sending_message = false;
                    self.state.anim.ops.generating_response = true;
                    self.state.cancelling = false;
                    self.state.activity = AgentActivityState::Thinking;
                }
            }
            CodexEvent::AgentMessageDelta {
                thread_id, delta, ..
            } => {
                if let Some((_, buf)) = self.pending_title_threads.get_mut(&thread_id) {
                    buf.push_str(&delta);
                } else {
                    self.state.streaming_buffer.push_str(&delta);
                    if matches!(
                        self.state.activity,
                        AgentActivityState::Idle | AgentActivityState::Completed
                    ) {
                        self.state.activity = AgentActivityState::Thinking;
                    }
                }
            }
            CodexEvent::ReasoningDelta {
                thread_id, delta, ..
            } => {
                if !self.pending_title_threads.contains_key(&thread_id) {
                    self.state.streaming_reasoning.push_str(&delta);
                    self.state.activity = AgentActivityState::Thinking;
                }
            }
            CodexEvent::ItemStarted { item, .. } => {
                let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                self.state.activity = classify_item_activity(&item);
                if kind == "mcpToolCall" {
                    self.state.anim.ops.mcp_tool_running = true;
                    let srv = item.get("server").and_then(|v| v.as_str()).unwrap_or("mcp");
                    let tool = item.get("tool").and_then(|v| v.as_str()).unwrap_or("tool");
                    self.state
                        .set_toast(format!("Running MCP tool {srv}.{tool}..."), false);
                }
            }
            CodexEvent::CommandOutputDelta { delta, .. } => {
                self.state.activity = AgentActivityState::WaitingForShellOutput;
                self.state.active_command_output.push_str(&delta);
                if self.state.active_command_output.len() > 4000 {
                    let keep_from = self.state.active_command_output.len() - 4000;
                    if let Some(pos) = self.state.active_command_output[keep_from..].find('\n') {
                        self.state
                            .active_command_output
                            .drain(..keep_from + pos + 1);
                    } else {
                        self.state.active_command_output.drain(..keep_from);
                    }
                }
            }
            CodexEvent::FileChangeDelta { .. } => {
                self.state.activity = AgentActivityState::WritingFiles;
            }
            CodexEvent::TurnPlanUpdated {
                thread_id, steps, ..
            } => {
                self.state.activity = AgentActivityState::Planning;
                if let Ok(todos) = self.storage.replace_todos_from_plan(&thread_id, &steps)
                    && self
                        .state
                        .active_conversation
                        .as_ref()
                        .is_some_and(|c| c.id == thread_id)
                {
                    self.state.todos = todos;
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
                if matches!(kind, "mcpToolCall" | "commandExecution" | "fileChange") {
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
                if let Some((target_conv_id, raw_title)) =
                    self.pending_title_threads.remove(&thread_id)
                {
                    self.state.auto_naming_in_flight.remove(&target_conv_id);
                    if let Some(clean) = sanitize_generated_title(&raw_title) {
                        self.apply_auto_generated_title(&target_conv_id, &clean)
                            .await;
                    }
                    return;
                }

                let text = std::mem::take(&mut self.state.streaming_buffer);
                self.state.streaming_reasoning.clear();
                self.state.streaming_turn_id = None;
                self.state.cancelling = false;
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

                    if !self.state.context_usage.is_exact {
                        self.state.refresh_context_estimate();
                    }
                }

                if status == "interrupted" {
                    self.state.activity = AgentActivityState::Cancelled;
                    self.state.set_toast("Operation cancelled.", false);
                } else if status == "failed" {
                    self.state.activity = AgentActivityState::Failed;
                    if let Some(msg) = error_message {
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
                } else {
                    self.state.activity = AgentActivityState::Completed;
                    self.spawn_refresh_quota();
                    if self
                        .state
                        .dcp_engine
                        .should_auto_trigger(&self.state.config.dcp, &self.state.context_usage)
                    {
                        self.run_dcp_compaction(false).await;
                    }
                    self.maybe_spawn_auto_naming(&thread_id).await;
                }
            }
            CodexEvent::ThreadTokenUsageUpdated {
                thread_id,
                total_tokens,
                last_total_tokens,
                last_input_tokens,
                last_output_tokens,
                last_cached_input_tokens,
                last_reasoning_tokens,
                model_context_window,
                ..
            } => {
                if self
                    .state
                    .active_conversation
                    .as_ref()
                    .is_some_and(|c| c.id == thread_id)
                {
                    let max_ctx =
                        model_context_window.or_else(|| self.state.active_model_context_window());
                    self.state.context_usage = ContextUsageState {
                        model_id: self.state.selected_model.clone(),
                        used_tokens: last_total_tokens,
                        max_context_tokens: max_ctx,
                        total_session_tokens: total_tokens,
                        input_tokens: last_input_tokens,
                        output_tokens: last_output_tokens,
                        cached_input_tokens: last_cached_input_tokens,
                        reasoning_tokens: last_reasoning_tokens,
                        is_exact: true,
                        last_updated_at: Some(Utc::now().timestamp()),
                    };
                    if self
                        .state
                        .dcp_engine
                        .should_auto_trigger(&self.state.config.dcp, &self.state.context_usage)
                    {
                        self.run_dcp_compaction(false).await;
                    }
                }
            }
            CodexEvent::ContextCompacted { thread_id, .. } => {
                self.state.anim.ops.compacting_context = false;
                if self.state.activity == AgentActivityState::CompressingContext {
                    self.state.activity = AgentActivityState::Completed;
                }
                if self
                    .state
                    .active_conversation
                    .as_ref()
                    .is_some_and(|c| c.id == thread_id)
                    && self.state.config.dcp.show_notifications
                {
                    self.state
                        .set_toast("Context compacted by Codex App Server", false);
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
                self.apply_rate_limits(Some(rate_limits));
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
                let policy_decision = match &req.kind {
                    ApprovalKind::CommandExecution { command, cwd, .. } => {
                        self.state.workspace.authorize(
                            &self.state.config.workspace,
                            WorkspaceAction::ExecuteCommand,
                            cwd.as_deref().map(std::path::Path::new),
                            command.as_deref(),
                        )
                    }
                    ApprovalKind::FileChange { reason, .. } => self.state.workspace.authorize(
                        &self.state.config.workspace,
                        WorkspaceAction::ModifyFile,
                        reason.as_deref().map(std::path::Path::new),
                        None,
                    ),
                    ApprovalKind::Permissions { .. } => self.state.workspace.authorize(
                        &self.state.config.workspace,
                        WorkspaceAction::ExternalPath,
                        None,
                        None,
                    ),
                    ApprovalKind::McpElicitation { .. } | ApprovalKind::UserInput { .. } => {
                        self.state.workspace.authorize(
                            &self.state.config.workspace,
                            WorkspaceAction::McpTool,
                            None,
                            None,
                        )
                    }
                };
                match policy_decision {
                    AuthzDecision::Deny { reason } => {
                        if let Some(client) = &self.codex {
                            let _ = client
                                .respond_approval(req.rpc_id, &req.kind, ApprovalChoice::Decline)
                                .await;
                        }
                        let _ = self.storage.record_mcp_audit(
                            "workspace",
                            "policy_deny",
                            "denied",
                            &reason,
                        );
                        self.state.set_toast(reason, true);
                    }
                    AuthzDecision::Allow => {
                        if let Some(client) = &self.codex {
                            let _ = client
                                .respond_approval(req.rpc_id, &req.kind, ApprovalChoice::AcceptOnce)
                                .await;
                        }
                        let _ = self.storage.record_mcp_audit(
                            "workspace",
                            "policy_allow",
                            "approved",
                            "Allowed by workspace permission policy",
                        );
                    }
                    AuthzDecision::RequireApproval { .. } => {
                        let default_sel = approval_default_selected(&req, &self.state.workspace);
                        self.state.activity = AgentActivityState::WaitingForApproval;
                        self.state.modal = Some(Modal::Approval {
                            req,
                            selected: default_sel,
                        });
                    }
                }
            }
            CodexEvent::ThreadNameUpdated { thread_id, title } => {
                if let Some(t) = title {
                    let is_manual = self
                        .storage
                        .get_conversation(&thread_id)
                        .ok()
                        .flatten()
                        .is_some_and(|c| c.title_manual);
                    if !is_manual {
                        let _ = self.storage.rename_conversation(&thread_id, &t);
                        self.reload_conversations_from_db();
                    }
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
            Ok(_) => {
                let label = if as_markdown {
                    "✓ Markdown copied"
                } else {
                    "✓ Message copied"
                };
                self.state.set_toast(label, false);
            }
            Err(e) => self.state.set_toast(format!("Copy failed: {e}"), true),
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
            Ok(_) => self
                .state
                .set_toast(format!("✓ Code copied ({})", block.language), false),
            Err(e) => self.state.set_toast(format!("Copy failed: {e}"), true),
        }
    }

    fn open_message_actions(&mut self, msg_idx: usize) {
        let Some(msg) = self.state.messages.get(msg_idx) else {
            return;
        };
        if message_actions_for(msg).is_empty() {
            return;
        }
        self.state.modal = Some(Modal::MessageActions {
            message_idx: msg_idx,
            selected: 0,
        });
    }

    fn execute_message_action(&mut self, msg_idx: usize, kind: MessageActionKind) {
        match kind {
            MessageActionKind::CopyPlain => self.copy_message_idx(msg_idx, false),
            MessageActionKind::CopyMarkdown => self.copy_message_idx(msg_idx, true),
            MessageActionKind::CopyCodeBlock(block_idx) => {
                let Some(msg) = self.state.messages.get(msg_idx) else {
                    return;
                };
                let blocks = extract_code_blocks(&msg.id, &msg.raw_markdown);
                let Some(block) = blocks.get(block_idx) else {
                    self.state.set_toast("No code block found to copy", true);
                    return;
                };
                match self.clipboard.copy_text(&block.code) {
                    Ok(_) => self
                        .state
                        .set_toast(format!("✓ Code copied ({})", block.language), false),
                    Err(e) => self.state.set_toast(format!("Copy failed: {e}"), true),
                }
            }
            MessageActionKind::ViewText => {
                if self.state.messages.get(msg_idx).is_some() {
                    self.state.modal = Some(Modal::MessageTextPreview {
                        message_idx: msg_idx,
                        scroll: 0,
                    });
                }
            }
            MessageActionKind::ReuseInComposer => {
                if let Some(msg) = self.state.messages.get(msg_idx) {
                    self.state.composer.set_text(&msg.raw_markdown);
                    self.state.focus = MainFocus::Composer;
                    self.state.set_toast("Copied into composer", false);
                }
            }
        }
    }

    fn apply_rate_limits(&mut self, rl: Option<RateLimitInfo>) {
        if let Some(ref info) = rl {
            let exhausted = info.ordinary_usage_allowed == Some(false)
                || info.rate_limit_reached_type.is_some()
                || info
                    .primary
                    .as_ref()
                    .is_some_and(|p| p.used_percent >= 100.0);
            if exhausted {
                let model = self.state.effective_model_display();
                let reset_at = info.primary.as_ref().and_then(|p| p.resets_at);
                let kind = info.rate_limit_reached_type.clone();
                let msg = format!(
                    "Account allowance reached{}.",
                    kind.as_deref()
                        .map(|k| format!(" ({k})"))
                        .unwrap_or_default()
                );
                self.state.usage_limit_notice = Some(UsageLimitNotice {
                    model,
                    message: msg,
                    reset_at,
                    rate_limit_type: kind,
                });
            } else {
                self.state.usage_limit_notice = None;
            }
        }
        self.state.rate_limits = rl.clone();
        let active_id = self.state.active_account_id.clone();
        let _ = self
            .storage
            .sync_active_account_state(&active_id, &self.state.auth, rl.as_ref());
        if let Ok(accs) = self.storage.list_accounts() {
            self.state.accounts = accs;
        }
    }

    async fn refresh_quota_now(&mut self) {
        let Some(client) = self.codex.as_ref() else {
            self.state
                .set_toast("Runtime unavailable for quota check", true);
            return;
        };
        match client.rate_limits_read().await {
            Ok(rl) => {
                self.apply_rate_limits(rl);
                self.state.set_toast("Quota refreshed", false);
            }
            Err(e) => self
                .state
                .set_toast(format!("Quota check failed: {e}"), true),
        }
    }

    fn spawn_refresh_quota(&self) {
        let Some(client) = self.codex.clone() else {
            return;
        };
        let tx = self.action_tx.clone();
        tokio::spawn(async move {
            let rl = client.rate_limits_read().await.ok().flatten();
            let _ = tx.send(InternalAction::RateLimitsLoaded(rl));
        });
    }

    async fn run_dcp_compaction(&mut self, manual: bool) {
        if !self.state.config.dcp.enabled && !manual {
            return;
        }
        let outcome = self.state.dcp_engine.analyze_and_prune(
            &self.state.config.dcp,
            &self.state.messages,
            &self.state.context_usage,
        );
        if outcome.pruned_count > 0 {
            self.state.messages = outcome.messages;
        }

        let mut server_compacted = false;
        if outcome.should_call_server_compact
            && let (Some(client), Some(conv)) =
                (self.codex.as_ref(), self.state.active_conversation.as_ref())
            && conv.source == ConversationSource::Native
        {
            self.state.anim.ops.compacting_context = true;
            match client.thread_compact_start(&conv.id).await {
                Ok(()) => server_compacted = true,
                Err(_) => self.state.anim.ops.compacting_context = false,
            }
        }

        if outcome.pruned_count > 0 || server_compacted {
            let before_tokens = self.state.context_usage.used_tokens;
            let after_est = outcome.est_tokens_saved.map(|s| (before_tokens - s).max(0));
            let strategy = if server_compacted && outcome.pruned_count > 0 {
                format!(
                    "{} + server compact",
                    self.state.config.dcp.strategy.label()
                )
            } else if server_compacted {
                "server thread/compact/start".into()
            } else {
                self.state.config.dcp.strategy.label().into()
            };
            let note = format!(
                "Pruned {} tool outputs{}",
                outcome.pruned_count,
                if server_compacted {
                    " and requested Codex server compaction"
                } else {
                    ""
                }
            );
            self.state.dcp_engine.record_event(
                &strategy,
                before_tokens,
                after_est,
                outcome.pruned_count,
                server_compacted,
                note,
            );
            if let Some(after) = after_est
                && !self.state.context_usage.is_exact
            {
                self.state.context_usage.used_tokens = after;
            }
            if self.state.config.dcp.show_notifications {
                self.state.set_toast(
                    format!(
                        "DCP: pruned {} tool items{}",
                        outcome.pruned_count,
                        if server_compacted {
                            " + triggered compaction"
                        } else {
                            ""
                        }
                    ),
                    false,
                );
            }
        } else if manual {
            self.state.set_toast(
                "Context already clean — nothing eligible for DCP pruning.",
                false,
            );
        }
    }

    async fn maybe_spawn_auto_naming(&mut self, thread_id: &str) {
        if !self.state.config.auto_name_conversations {
            return;
        }
        if self.state.auto_naming_in_flight.contains(thread_id) {
            return;
        }
        let Some(conv) = self.state.active_conversation.as_ref() else {
            return;
        };
        if conv.id != thread_id || !should_auto_name(conv, &self.state.messages) {
            return;
        }

        let prompt = build_auto_title_prompt(&self.state.messages);
        let target_conv_id = conv.id.clone();
        self.state
            .auto_naming_in_flight
            .insert(target_conv_id.clone());

        let Some(client) = self.codex.clone() else {
            self.state.auto_naming_in_flight.remove(&target_conv_id);
            return;
        };
        let model = self.state.selected_model.clone();
        let cwd = self.state.workspace.root.to_string_lossy().to_string();
        let fallback_title = self
            .state
            .messages
            .iter()
            .find(|m| m.role == MessageRole::User)
            .and_then(|m| sanitize_generated_title(&m.raw_markdown))
            .unwrap_or_else(|| "Chat Session".into());
        let tx = self.action_tx.clone();

        tokio::spawn(async move {
            match client.thread_start_ephemeral(model.as_deref(), &cwd).await {
                Ok(eph) => {
                    let _ = tx.send(InternalAction::AutoTitleThreadReady {
                        ephemeral_thread_id: eph.id.clone(),
                        target_conv_id: target_conv_id.clone(),
                    });
                    if client
                        .turn_start(&eph.id, &prompt, model.as_deref(), Some("never"))
                        .await
                        .is_err()
                    {
                        let _ = tx.send(InternalAction::AutoTitleFallback {
                            target_conv_id,
                            title: fallback_title,
                        });
                    }
                }
                Err(_) => {
                    let _ = tx.send(InternalAction::AutoTitleFallback {
                        target_conv_id,
                        title: fallback_title,
                    });
                }
            }
        });
    }

    async fn apply_auto_generated_title(&mut self, conv_id: &str, title: &str) {
        if let Ok(Some(conv)) = self.storage.get_conversation(conv_id)
            && (conv.title_manual || conv.auto_named)
        {
            return;
        }
        let _ = self
            .storage
            .rename_conversation_with_flags(conv_id, title, false, true);
        if let Some(client) = &self.codex {
            let _ = client.thread_name_set(conv_id, title).await;
        }
        if let Some(active) = &mut self.state.active_conversation
            && active.id == conv_id
            && !active.title_manual
        {
            active.title = title.to_string();
            active.auto_named = true;
        }
        self.reload_conversations_from_db();
    }

    /// Cancel any active turn, approval request, or login flow cleanly.
    pub async fn cancel_active_operation(&mut self) {
        if let Some(turn_id) = self.state.streaming_turn_id.clone() {
            if let (Some(client), Some(conv)) =
                (self.codex.as_ref(), self.state.active_conversation.as_ref())
            {
                self.state.cancelling = true;
                match client.turn_interrupt(&conv.id, &turn_id).await {
                    Ok(()) => {
                        self.state
                            .set_toast("Cancelling active operation...", false);
                    }
                    Err(e) => {
                        self.state.cancelling = false;
                        self.state
                            .set_toast(format!("Failed to interrupt turn: {e}"), true);
                    }
                }
            }
            return;
        }
        if matches!(self.state.modal, Some(Modal::Approval { .. })) {
            if let Some(Modal::Approval { req, .. }) = self.state.modal.take() {
                self.resolve_approval_modal(req, ApprovalChoice::Decline)
                    .await;
                self.state.activity = AgentActivityState::Cancelled;
            }
            return;
        }
        if self.state.auth.is_in_progress() {
            self.cancel_active_login();
            return;
        }
        if self.state.activity.is_active() {
            self.state.activity = AgentActivityState::Cancelled;
            self.state.anim.ops.clear_all();
            self.state.set_toast("Operation cancelled.", false);
        } else {
            self.state
                .set_toast("No active operation to cancel.", false);
        }
    }

    pub async fn send_or_slash(&mut self, text: String) {
        self.state.slash_dismissed = false;
        self.state.slash_selected = 0;
        if text.trim_start().starts_with('/') {
            self.execute_slash_command(text.trim()).await;
        } else {
            self.send_user_message(text).await;
        }
    }

    pub async fn execute_slash_command(&mut self, raw: &str) {
        match resolve_slash_command(raw) {
            SlashCommandLookup::NotSlash => {}
            SlashCommandLookup::Unknown(cmd) => {
                self.state.set_toast(
                    format!("Unknown command '{cmd}'. Type /help to list available commands."),
                    true,
                );
            }
            SlashCommandLookup::Matched { cmd, arg } => match cmd.action {
                SlashCommandAction::NewChat => self.new_chat().await,
                SlashCommandAction::Sessions => {
                    self.state.sidebar_visible = true;
                    self.state.focus = MainFocus::Sidebar;
                    self.state.set_toast("Sidebar sessions focused", false);
                }
                SlashCommandAction::SwitchConversation => {
                    if arg.is_empty() {
                        self.state.modal = Some(Modal::Search {
                            query: String::new(),
                            hits: Vec::new(),
                            selected: 0,
                        });
                    } else if let Some(found) = self
                        .state
                        .conversations
                        .iter()
                        .find(|c| {
                            c.id == arg || c.title.to_lowercase().contains(&arg.to_lowercase())
                        })
                        .cloned()
                    {
                        self.open_conversation(found).await;
                    } else {
                        self.state.modal = Some(Modal::Search {
                            query: arg,
                            hits: Vec::new(),
                            selected: 0,
                        });
                    }
                }
                SlashCommandAction::RenameConversation => {
                    if let Some(conv) = self.state.active_conversation.clone() {
                        if arg.is_empty() {
                            self.state.modal = Some(Modal::RenameConversation {
                                conv_id: conv.id,
                                title_input: conv.title,
                            });
                        } else {
                            let _ = self
                                .storage
                                .rename_conversation_with_flags(&conv.id, &arg, true, true);
                            if let Some(client) = &self.codex {
                                let _ = client.thread_name_set(&conv.id, &arg).await;
                            }
                            if let Some(active) = &mut self.state.active_conversation {
                                active.title = arg.clone();
                                active.title_manual = true;
                            }
                            self.reload_conversations_from_db();
                            self.state.set_toast(format!("Renamed to '{arg}'"), false);
                        }
                    } else {
                        self.state
                            .set_toast("Open a conversation before renaming.", true);
                    }
                }
                SlashCommandAction::DeleteConversation => {
                    if let Some(conv) = self.state.active_conversation.clone() {
                        self.state.modal = Some(Modal::ConfirmDeleteConversation {
                            conv_id: conv.id,
                            title: conv.title,
                            selected: 1, // Default to Cancel for destructive action
                        });
                    } else {
                        self.state
                            .set_toast("No active conversation to delete.", true);
                    }
                }
                SlashCommandAction::ArchiveConversation => {
                    if let Some(conv) = self.state.active_conversation.clone() {
                        let next = !conv.archived;
                        let _ = self.storage.set_archived(&conv.id, next);
                        if conv.source == ConversationSource::Native
                            && let Some(client) = &self.codex
                        {
                            let _ = if next {
                                client.thread_archive(&conv.id).await
                            } else {
                                client.thread_unarchive(&conv.id).await
                            };
                        }
                        self.reload_conversations_from_db();
                        self.state.set_toast(
                            if next {
                                "Conversation archived"
                            } else {
                                "Conversation unarchived"
                            },
                            false,
                        );
                    } else {
                        self.state
                            .set_toast("No active conversation to archive.", true);
                    }
                }
                SlashCommandAction::Settings => {
                    self.state.screen = Screen::Settings;
                }
                SlashCommandAction::Models => {
                    self.state.modal = Some(Modal::ModelSelector { selected: 0 });
                }
                SlashCommandAction::Accounts => {
                    self.state.settings_category = SettingsCategory::Accounts;
                    self.state.screen = Screen::Settings;
                }
                SlashCommandAction::Quota => {
                    self.refresh_quota_now().await;
                    self.state.settings_category = SettingsCategory::Quota;
                    self.state.screen = Screen::Settings;
                }
                SlashCommandAction::Workspace => {
                    self.state.settings_category = SettingsCategory::Workspace;
                    self.state.screen = Screen::Settings;
                }
                SlashCommandAction::Context => {
                    self.state.settings_category = SettingsCategory::Context;
                    self.state.screen = Screen::Settings;
                }
                SlashCommandAction::Compact => {
                    if let (Some(client), Some(conv)) =
                        (self.codex.as_ref(), self.state.active_conversation.as_ref())
                    {
                        self.state.activity = AgentActivityState::CompressingContext;
                        self.state.anim.ops.compacting_context = true;
                        match client.thread_compact_start(&conv.id).await {
                            Ok(()) => self
                                .state
                                .set_toast("Requested Codex context compaction...", false),
                            Err(e) => {
                                self.state.anim.ops.compacting_context = false;
                                self.state.activity = AgentActivityState::Failed;
                                self.state.set_toast(e.to_string(), true);
                            }
                        }
                    } else {
                        self.state
                            .set_toast("Start a native conversation before compacting.", true);
                    }
                }
                SlashCommandAction::DcpOpen => {
                    self.state.settings_category = SettingsCategory::Dcp;
                    self.state.screen = Screen::Settings;
                }
                SlashCommandAction::DcpRun => {
                    self.run_dcp_compaction(true).await;
                }
                SlashCommandAction::Todo => {
                    if !arg.is_empty()
                        && let Some(conv) = &self.state.active_conversation
                    {
                        let clean = arg.strip_prefix("add ").unwrap_or(&arg).trim();
                        if !clean.is_empty() {
                            let now_ts = Utc::now().timestamp();
                            let item = crate::domain::TodoItem {
                                id: format!(
                                    "todo-{}-{}",
                                    Utc::now().timestamp_millis(),
                                    self.state.todos.len()
                                ),
                                conversation_id: conv.id.clone(),
                                position: self.state.todos.len() as i64,
                                title: clean.to_string(),
                                details: None,
                                status: TodoStatus::Pending,
                                verified: false,
                                created_at: now_ts,
                                updated_at: now_ts,
                            };
                            if self.storage.upsert_todo_item(&item).is_ok() {
                                self.state.todos =
                                    self.storage.list_todos(&conv.id).unwrap_or_default();
                            }
                        }
                    }
                    self.state.modal = Some(Modal::TodoInspector {
                        selected: self.state.todo_selected,
                    });
                }
                SlashCommandAction::Cancel => {
                    self.cancel_active_operation().await;
                }
                SlashCommandAction::Help => {
                    self.state.screen = Screen::Help;
                }
            },
        }
    }

    fn toggle_todo_at(&mut self, idx: usize) {
        let Some(item) = self.state.todos.get(idx).cloned() else {
            return;
        };
        let next = match item.status {
            TodoStatus::Pending => TodoStatus::InProgress,
            TodoStatus::InProgress => TodoStatus::Completed,
            TodoStatus::Completed => TodoStatus::Cancelled,
            TodoStatus::Cancelled => TodoStatus::Pending,
        };
        let verified = next == TodoStatus::Completed;
        match self.storage.set_todo_status(&item.id, next, verified) {
            Ok(()) => {
                self.state.todos = self
                    .storage
                    .list_todos(&item.conversation_id)
                    .unwrap_or_default();
                self.state
                    .set_toast(format!("TODO '{}' → {}", item.title, next.label()), false);
            }
            Err(e) => self.state.set_toast(e.to_string(), true),
        }
    }

    async fn switch_active_account(&mut self, account_id: &str) {
        if self.state.active_account_id == account_id {
            self.state
                .set_toast("That account is already active.", false);
            return;
        }
        if let Err(e) = self.storage.set_active_account(account_id) {
            self.state.set_toast(e.to_string(), true);
            return;
        }

        // Safely isolate session/thread state across accounts: never assume threads belong to the new account.
        if let Some(old) = self.codex.take() {
            old.shutdown().await;
        }
        self.codex_rx = None;
        self.active_login_id = None;
        self.pending_title_threads.clear();
        self.state.active_conversation = None;
        self.state.messages.clear();
        self.state.todos.clear();
        self.state.models.clear();
        self.state.rate_limits = None;
        self.state.usage_limit_notice = None;
        self.state.streaming_turn_id = None;
        self.state.streaming_buffer.clear();
        self.state.activity = AgentActivityState::Idle;
        self.state.active_account_id = account_id.to_string();
        if let Ok(accs) = self.storage.list_accounts() {
            self.state.accounts = accs;
        }
        self.state.set_auth(AuthFlowState::RefreshingSession);
        self.state.screen = Screen::Welcome;
        self.spawn_connect_runtime();
        self.state.set_toast(
            "Switched active account profile; verifying session...",
            false,
        );
    }

    async fn create_new_account(&mut self, label: &str) {
        let slug: String = label
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .trim_matches('-')
            .to_string();
        let id = format!(
            "acct-{}-{}",
            if slug.is_empty() { "profile" } else { &slug },
            Utc::now().timestamp_millis() % 100_000
        );
        let profile_dir = self.paths.data_dir.join("accounts").join(&id);
        if let Err(e) = std::fs::create_dir_all(&profile_dir) {
            self.state
                .set_toast(format!("Failed creating account dir: {e}"), true);
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&profile_dir, std::fs::Permissions::from_mode(0o700));
        }

        let now_ts = Utc::now().timestamp();
        let profile = crate::domain::AccountProfile {
            id: id.clone(),
            label: label.to_string(),
            codex_home: profile_dir.to_string_lossy().to_string(),
            email: None,
            plan_type: None,
            workspace_name: None,
            auth_state: "Unauthenticated".into(),
            rate_limits: None,
            last_refreshed_at: None,
            is_active: false,
            created_at: now_ts,
            updated_at: now_ts,
        };
        if let Err(e) = self.storage.upsert_account(&profile) {
            self.state.set_toast(e.to_string(), true);
            return;
        }
        self.switch_active_account(&id).await;
    }

    fn rename_account(&mut self, account_id: &str, new_label: &str) {
        match self.storage.rename_account_label(account_id, new_label) {
            Ok(()) => {
                if let Ok(accs) = self.storage.list_accounts() {
                    self.state.accounts = accs;
                }
                self.state
                    .set_toast(format!("Renamed account to '{new_label}'"), false);
            }
            Err(e) => self.state.set_toast(e.to_string(), true),
        }
    }

    fn remove_account(&mut self, account_id: &str) {
        if account_id == "default" {
            self.state
                .set_toast("Default Codex account profile cannot be deleted.", true);
            return;
        }
        let target_dir = self
            .state
            .accounts
            .iter()
            .find(|a| a.id == account_id)
            .map(|a| a.codex_home.clone());
        match self.storage.remove_account(account_id) {
            Ok(()) => {
                if let Some(dir) = target_dir
                    && !dir.is_empty()
                {
                    let p = PathBuf::from(dir);
                    let accounts_root = self.paths.data_dir.join("accounts");
                    if p.starts_with(&accounts_root) {
                        let _ = std::fs::remove_dir_all(&p);
                    }
                }
                if let Ok(accs) = self.storage.list_accounts() {
                    self.state.accounts = accs;
                }
                self.state.set_toast("Removed account profile.", false);
            }
            Err(e) => self.state.set_toast(e.to_string(), true),
        }
    }

    async fn delete_conversation_confirmed(&mut self, conv_id: &str) {
        let is_native = self
            .state
            .conversations
            .iter()
            .find(|c| c.id == conv_id)
            .is_some_and(|c| c.source == ConversationSource::Native);
        if is_native && let Some(client) = &self.codex {
            let _ = client.thread_delete(conv_id).await;
        }
        if let Err(e) = self.storage.delete_conversation(conv_id) {
            self.state.set_toast(e.to_string(), true);
            return;
        }
        if self
            .state
            .active_conversation
            .as_ref()
            .is_some_and(|c| c.id == conv_id)
        {
            self.state.active_conversation = None;
            self.state.messages.clear();
            self.state.todos.clear();
        }
        self.reload_conversations_from_db();
        self.state.set_toast("Conversation deleted.", false);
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

    pub fn refresh_opencode_sessions(&mut self) {
        if self.state.loading_opencode {
            return;
        }
        self.state.loading_opencode = true;
        let workspace = self.state.workspace.root.clone();
        let tx = self.action_tx.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                let sessions = crate::opencode::discover_sessions_for_workspace(&workspace)?;
                let counts = sessions
                    .iter()
                    .map(|s| (s.id.clone(), crate::opencode::count_session_messages(&s.id)))
                    .collect::<HashMap<_, _>>();
                Ok::<_, ChatyError>((sessions, counts))
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()));
            let _ = tx.send(InternalAction::OpenCodeSessionsLoaded(result));
        });
    }

    pub fn open_opencode_session_by_index(&mut self, idx: usize) {
        if self.state.loading_opencode {
            return;
        }
        let Some(session) = self.state.opencode_sessions.get(idx).cloned() else {
            return;
        };
        self.state.loading_opencode = true;
        let session_id = session.id.clone();
        let tx = self.action_tx.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                crate::opencode::load_session_messages(&session_id)
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()));
            let _ = tx.send(InternalAction::OpenCodeSessionOpened { session, result });
        });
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
