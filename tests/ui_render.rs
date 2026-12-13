use std::path::Path;

use chaty::app::AppRuntime;
use chaty::clipboard::ClipboardDiagnostics;
use chaty::config::{AmoledAccent, AppConfig, ColorMode};
use chaty::domain::{
    ApprovalKind, AuthFlowState, ConnectionState, Conversation, ConversationSource, Message,
    MessageRole, PendingApproval, UsageLimitNotice,
};
use chaty::security::AppPaths;
use chaty::theme::{EffectiveColorDepth, ThemeManager};
use chaty::ui::logo::logo_lines;
use chaty::ui::{MainFocus, Modal, Screen, SettingsCategory, UiState, render_app};
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::tempdir;

fn make_state() -> (UiState, chaty::theme::Theme) {
    let dir = tempdir().unwrap();
    let mgr = ThemeManager::load(dir.path());
    let theme = mgr.resolve_with_accent("amoled", AmoledAccent::Blue, ColorMode::Truecolor);
    let diag = ClipboardDiagnostics {
        wayland_display: true,
        wl_copy_found: false,
        x11_display: false,
        xclip_found: true,
        xsel_found: false,
        osc52_supported: true,
        active_provider: "osc52".into(),
    };
    let state = UiState::new(AppConfig::default(), diag, mgr.list());
    (state, theme)
}

fn mouse_click(col: u16, row: u16) -> (MouseEvent, MouseEvent) {
    (
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        },
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        },
    )
}

fn test_paths(base: &Path) -> AppPaths {
    AppPaths {
        config_dir: base.join("config"),
        data_dir: base.join("data"),
        cache_dir: base.join("cache"),
        themes_dir: base.join("config/themes"),
        config_file: base.join("config/config.toml"),
        mcp_file: base.join("config/mcp.toml"),
        plugins_file: base.join("config/plugins.json"),
        db_file: base.join("data/chaty.db"),
        log_file: base.join("cache/chaty.log"),
    }
}

#[test]
fn ui_renders_welcome_logo_main_80x24_and_120x40_without_panics() {
    let (mut state, theme) = make_state();

    // 1. Welcome screen shows full ASCII logo and no offline-bypass option
    let backend = TestBackend::new(90, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| render_app(f, &mut state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();
    let buf_str = format!("{:?}", terminal.backend().buffer());
    assert!(buf_str.contains("██████"));
    assert!(!buf_str.contains("Offline Workspace"));

    // Compact logo fallback on narrow container
    let compact = logo_lines(&theme, 30, 6);
    assert_eq!(compact.len(), 1);

    // 2. WaitingForBrowser login progress screen renders step checklist & spinner
    state.set_auth(AuthFlowState::WaitingForBrowser {
        login_id: "l1".into(),
        auth_url: "https://auth.openai.com/oauth".into(),
        browser_opened: true,
        browser_open_error: None,
    });
    terminal
        .draw(|f| render_app(f, &mut state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();
    let auth_buf = format!("{:?}", terminal.backend().buffer());
    assert!(auth_buf.contains("Browser authorization opened"));
    assert!(auth_buf.contains("Waiting for browser authorization"));

    // 3. Main screen with conversation, generating indicator, usage limit banner, and command palette
    state.screen = Screen::Main;
    state.connection = ConnectionState::Connected {
        codex_home: "/home/user/.codex".into(),
        user_agent: "codex/0.177".into(),
    };
    state.set_auth(AuthFlowState::Authenticated {
        email: Some("alex@example.com".into()),
        plan_type: Some("plus".into()),
        workspace_name: None,
    });
    state.active_conversation = Some(Conversation {
        id: "t1".into(),
        source: ConversationSource::Native,
        title: "Demo".into(),
        title_manual: false,
        auto_named: false,
        model: Some("gpt-5".into()),
        provider: Some("openai".into()),
        archived: false,
        bookmarked: false,
        continued_from_id: None,
        import_batch_id: None,
        created_at: 1,
        updated_at: 2,
        metadata_json: None,
    });
    state.messages.push(Message {
        id: "m1".into(),
        conversation_id: "t1".into(),
        seq: 0,
        role: MessageRole::Assistant,
        content: "Hello".into(),
        raw_markdown: "```rust\nlet x = 1;\n```".into(),
        model: Some("gpt-5".into()),
        tool_name: None,
        tool_server: None,
        tool_status: None,
        mcp_app_uri: None,
        created_at: 2,
    });
    state.streaming_turn_id = Some("turn-1".into());
    state.anim.ops.generating_response = true;
    state.streaming_buffer = "Streaming text...".into();
    state.usage_limit_notice = Some(UsageLimitNotice {
        model: "gpt-5".into(),
        message: "Allowance exhausted".into(),
        reset_at: Some(1700000000),
        rate_limit_type: None,
    });

    let mut term120 = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term120
        .draw(|f| render_app(f, &mut state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();
    let main_buf = format!("{:?}", term120.backend().buffer());
    assert!(main_buf.contains("SIGNED IN"));
    assert!(main_buf.contains("Generating"));

    // Completion removes Generating indicator
    state.streaming_turn_id = None;
    state.anim.ops.generating_response = false;
    state.streaming_buffer.clear();
    term120
        .draw(|f| render_app(f, &mut state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();
    let done_buf = format!("{:?}", term120.backend().buffer());
    assert!(!done_buf.contains("Generating"));

    state.modal = Some(Modal::CommandPalette {
        query: "theme".into(),
        selected: 0,
    });
    term120
        .draw(|f| render_app(f, &mut state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();

    // Narrow 80x24
    let mut term80 = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term80
        .draw(|f| render_app(f, &mut state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();

    // Integrations, Settings, Help
    state.modal = None;
    for scr in [Screen::Integrations, Screen::Settings, Screen::Help] {
        state.screen = scr;
        term80
            .draw(|f| render_app(f, &mut state, &theme, EffectiveColorDepth::Truecolor))
            .unwrap();
    }
}

#[tokio::test]
async fn mouse_clicks_scroll_drag_safety_resize_and_disabled_fallback() {
    let dir = tempdir().unwrap();
    let mut app = AppRuntime::bootstrap(test_paths(dir.path())).unwrap();
    assert!(!app.state.config.appearance.mouse_enabled);
    app.state.config.appearance.mouse_enabled = true;
    app.state.set_auth(AuthFlowState::Authenticated {
        email: Some("alex@example.com".into()),
        plan_type: Some("plus".into()),
        workspace_name: None,
    });
    app.state.screen = Screen::Main;
    for i in 0..3 {
        let conv = Conversation {
            id: format!("c{i}"),
            source: ConversationSource::Native,
            title: format!("Conversation {i}"),
            title_manual: false,
            auto_named: false,
            model: Some("gpt-5".into()),
            provider: Some("openai".into()),
            archived: false,
            bookmarked: false,
            continued_from_id: None,
            import_batch_id: None,
            created_at: i as i64,
            updated_at: i as i64,
            metadata_json: None,
        };
        app.storage.upsert_conversation(&conv).unwrap();
        app.state.conversations.push(conv);
    }

    let mgr = ThemeManager::load(&app.paths.themes_dir);
    let theme = mgr.resolve("amoled", ColorMode::Truecolor);
    let mut term = Terminal::new(TestBackend::new(110, 32)).unwrap();
    term.draw(|f| render_app(f, &mut app.state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();

    // 1. Click second conversation in sidebar
    let item1 = app.state.layout.sidebar_items[1].1;
    let (down, up) = mouse_click(item1.x + 1, item1.y);
    app.handle_mouse(down).await;
    app.handle_mouse(up).await;
    assert_eq!(app.state.sidebar_selected, 1);

    // 2. Drag selection (different down vs up coordinates) must NOT activate click
    let item0 = app.state.layout.sidebar_items[0].1;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: item0.x,
        row: item0.y,
        modifiers: KeyModifiers::NONE,
    })
    .await;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: item0.x + 5,
        row: item0.y,
        modifiers: KeyModifiers::NONE,
    })
    .await;
    assert_eq!(app.state.sidebar_selected, 1);

    // 3. Scroll up/down inside chat area
    let chat_rect = app.state.layout.chat_area.unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: chat_rect.x + 2,
        row: chat_rect.y + 2,
        modifiers: KeyModifiers::NONE,
    })
    .await;
    assert_eq!(app.state.chat_scroll_from_bottom, 3);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: chat_rect.x + 2,
        row: chat_rect.y + 2,
        modifiers: KeyModifiers::NONE,
    })
    .await;
    assert_eq!(app.state.chat_scroll_from_bottom, 0);

    // 4. Click composer focuses composer; click chat focuses messages
    let comp_rect = app.state.layout.composer_area.unwrap();
    let (cd, cu) = mouse_click(comp_rect.x + 2, comp_rect.y + 1);
    app.handle_mouse(cd).await;
    app.handle_mouse(cu).await;
    assert_eq!(app.state.focus, MainFocus::Composer);

    // 5. Resize and click Settings -> Appearance -> AMOLED Orange swatch
    app.state.screen = Screen::Settings;
    app.state.settings_category = SettingsCategory::Appearance;
    let mut small_term = Terminal::new(TestBackend::new(84, 24)).unwrap();
    small_term
        .draw(|f| render_app(f, &mut app.state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();
    let orange_rect = app
        .state
        .layout
        .settings_accent_swatches
        .iter()
        .find(|(a, _)| *a == AmoledAccent::Orange)
        .unwrap()
        .1;
    let (od, ou) = mouse_click(orange_rect.x + 1, orange_rect.y);
    app.handle_mouse(od).await;
    app.handle_mouse(ou).await;
    assert_eq!(
        app.state.config.appearance.amoled_accent,
        AmoledAccent::Orange
    );

    // 6. Modal approval click
    app.state.modal = Some(Modal::Approval {
        req: PendingApproval {
            rpc_id: serde_json::json!(42),
            thread_id: Some("t1".into()),
            turn_id: Some("turn1".into()),
            item_id: Some("i1".into()),
            kind: ApprovalKind::CommandExecution {
                command: Some("ls".into()),
                cwd: Some("/tmp".into()),
                reason: Some("inspect".into()),
            },
        },
        selected: 2,
    });
    small_term
        .draw(|f| render_app(f, &mut app.state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();
    let cancel_btn = app
        .state
        .layout
        .modal_items
        .iter()
        .find(|(idx, _)| *idx == 3)
        .expect("Cancel button rect in Approval modal")
        .1;
    let (xd, xu) = mouse_click(cancel_btn.x + 1, cancel_btn.y);
    app.handle_mouse(xd).await;
    app.handle_mouse(xu).await;
    assert!(app.state.modal.is_none());

    // 7. Disabled mouse reporting ignores mouse events cleanly
    app.state.config.appearance.mouse_enabled = false;
    app.state.chat_scroll_from_bottom = 0;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 10,
        row: 10,
        modifiers: KeyModifiers::NONE,
    })
    .await;
    assert_eq!(app.state.chat_scroll_from_bottom, 0);
}
