use std::fs;
use std::path::Path;

use chaty::app::{AppRuntime, restore_terminal_modes};
use chaty::config::{AmoledAccent, ClipboardProviderPref, ColorMode};
use chaty::domain::{
    AuthFlowState, Conversation, ConversationSource, Message, MessageRole, RateLimitInfo,
};
use chaty::opencode::{discover_sessions_from_db, load_session_messages_from_db};
use chaty::security::AppPaths;
use chaty::theme::{EffectiveColorDepth, ThemeManager};
use chaty::ui::{MainFocus, Screen, UiState, render_app};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, style::Color};
use rusqlite::Connection;
use tempfile::tempdir;

fn test_paths(base: &Path) -> AppPaths {
    AppPaths {
        config_dir: base.join("config"),
        data_dir: base.join("data"),
        cache_dir: base.join("cache"),
        themes_dir: base.join("config/themes"),
        config_file: base.join("config/config.toml"),
        mcp_file: base.join("config/mcp.toml"),
        plugins_file: base.join("config/plugins.toml"),
        db_file: base.join("data/chaty.db"),
        log_file: base.join("data/chaty.log"),
    }
}

fn create_opencode_db(path: &Path, workspace: &Path, other: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT NOT NULL, name TEXT, time_created INTEGER, time_updated INTEGER, sandboxes TEXT NOT NULL);
         CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, workspace_id TEXT, parent_id TEXT, slug TEXT NOT NULL, directory TEXT NOT NULL, path TEXT, title TEXT NOT NULL, version TEXT NOT NULL, share_url TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, time_archived INTEGER, metadata TEXT, model TEXT);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project VALUES ('p1', ?1, 'Chaty', 1, 2, '{}')",
        [workspace.to_string_lossy().to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project VALUES ('p2', ?1, 'Other', 1, 2, '{}')",
        [other.to_string_lossy().to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated, model) VALUES ('ses1','p1','ses1',?1,'AMOLED session','1',1000000,2000000,'gpt-5')",
        [workspace.to_string_lossy().to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated, model) VALUES ('ses2','p2','ses2',?1,'Other workspace','1',1000000,3000000,'gpt-5')",
        [other.to_string_lossy().to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated, time_archived, model) VALUES ('ses3','p1','ses3',?1,'Archived','1',1000000,4000000,1,'gpt-5')",
        [workspace.to_string_lossy().to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message VALUES ('m1','ses1',1000,1000,?1)",
        [r#"{"role":"user","time":{"created":1000},"model":{"providerID":"openai","modelID":"gpt-5"}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message VALUES ('m2','ses1',2000,2000,?1)",
        [r#"{"role":"assistant","modelID":"gpt-5","time":{"created":2000}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message VALUES ('m3','ses1',3000,3000,?1)",
        [r#"{"role":"user","time":{"created":3000}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p1','m1','ses1',1000,1000,?1)",
        [r#"{"type":"text","text":"Please fix the accent"}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p2','m2','ses1',2000,2000,?1)",
        [r#"{"type":"text","text":"Working on it"}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p3','m2','ses1',2100,2100,?1)",
        [r#"{"type":"tool","tool":"write","state":{"status":"completed"},"input":{"file":"a.rs"},"output":"token sk-ant-abcdefghijklmnopqrstuvwxyz"}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p4','m3','ses1',3000,3000,?1)",
        [r#"{"type":"text","text":"Thanks","ignored":true}"#],
    )
    .unwrap();
    conn.close().unwrap();
}

fn buffer_text(term: &Terminal<TestBackend>) -> String {
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn region_has_fg(term: &Terminal<TestBackend>, rect: ratatui::layout::Rect, color: Color) -> bool {
    let buf = term.backend().buffer();
    (rect.x..rect.x + rect.width).any(|x| {
        (rect.y..rect.y + rect.height).any(|y| {
            let cell = &buf[(x, y)];
            !cell.symbol().trim().is_empty() && cell.fg == color
        })
    })
}

fn region_has_bg(term: &Terminal<TestBackend>, rect: ratatui::layout::Rect, color: Color) -> bool {
    let buf = term.backend().buffer();
    (rect.x..rect.x + rect.width).any(|x| {
        (rect.y..rect.y + rect.height)
            .any(|y| buf[(x, y)].symbol() != " " && buf[(x, y)].bg == color)
    })
}

#[test]
fn opencode_discovery_is_workspace_scoped_and_read_only() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("workspace");
    let other = dir.path().join("other");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&other).unwrap();
    let db = dir.path().join("opencode.db");
    create_opencode_db(&db, &ws, &other);
    let before = fs::read(&db).unwrap();

    let found = discover_sessions_from_db(&db, &ws).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, "ses1");
    assert_eq!(found[0].title, "AMOLED session");
    assert_eq!(found[0].model.as_deref(), Some("gpt-5"));

    let msgs = load_session_messages_from_db(&db, "ses1").unwrap();
    assert_eq!(msgs.len(), 2, "ignored parts must be dropped");
    assert_eq!(msgs[0].role, MessageRole::User);
    assert_eq!(msgs[1].role, MessageRole::Assistant);
    assert_eq!(msgs[0].model.as_deref(), Some("gpt-5"));
    assert!(msgs[1].content.contains("[Tool:write]"));
    assert!(msgs[1].content.contains("status=completed"));
    assert!(!msgs[1].content.contains("sk-ant-"));

    assert_eq!(
        fs::read(&db).unwrap(),
        before,
        "OpenCode DB must remain unchanged"
    );
}

#[test]
fn amoled_accents_propagate_to_footer_shortcuts_and_top_bar() {
    let dir = tempdir().unwrap();
    let themes = dir.path().join("themes");
    fs::create_dir_all(&themes).unwrap();
    let tm = ThemeManager::load(&themes);
    let mut state = UiState::new(
        chaty::config::AppConfig::default(),
        chaty::clipboard::ClipboardService::new(ClipboardProviderPref::Auto, false).diagnostics(),
        tm.list(),
    );
    state.screen = Screen::Main;
    state.config.theme = "amoled".into();
    state.focus = MainFocus::Sidebar;
    state.sidebar_selected = 0;
    state.conversations.push(Conversation {
        id: "accent-session".into(),
        source: ConversationSource::Native,
        title: "Accent session".into(),
        title_manual: true,
        auto_named: false,
        model: None,
        provider: None,
        archived: false,
        bookmarked: false,
        continued_from_id: None,
        import_batch_id: None,
        created_at: 100,
        updated_at: 100,
        metadata_json: None,
    });
    state.rate_limits = Some(RateLimitInfo {
        rate_limit_reached_type: Some("weekly".into()),
        ..Default::default()
    });

    let mut colors = Vec::new();
    let mut selections = Vec::new();
    for accent in AmoledAccent::ALL {
        state.config.appearance.amoled_accent = *accent;
        let theme = tm.resolve_with_accent("amoled", *accent, ColorMode::Truecolor);
        let previous_primary = colors.last().copied();
        let previous_selection = selections.last().copied();
        colors.push(theme.primary);
        selections.push(theme.selection_background);
        let mut term = Terminal::new(TestBackend::new(120, 20)).unwrap();
        term.draw(|f| render_app(f, &mut state, &theme, EffectiveColorDepth::Truecolor))
            .unwrap();
        let txt = buffer_text(&term);
        assert!(
            txt.contains("Ctrl+K"),
            "footer shortcut missing for {accent:?}"
        );
        assert!(
            txt.contains("◫"),
            "workspace folder icon missing for {accent:?}"
        );

        let model_rect = state.layout.top_bar_model.unwrap();
        let workspace_rect = state.layout.top_bar_workspace.unwrap();
        let quota_rect = state.layout.top_bar_quota.unwrap();
        let selected_rect = state.layout.sidebar_items.first().unwrap().1;
        assert!(region_has_fg(&term, model_rect, theme.primary));
        assert!(region_has_fg(&term, workspace_rect, theme.primary));
        assert!(region_has_fg(&term, quota_rect, theme.error));
        assert!(region_has_bg(
            &term,
            selected_rect,
            theme.selection_background
        ));

        let footer_row = txt
            .lines()
            .position(|line| line.contains("Ctrl+K"))
            .unwrap() as u16;
        let footer_rect = ratatui::layout::Rect {
            x: 0,
            y: footer_row,
            width: 120,
            height: 1,
        };
        assert!(region_has_fg(&term, footer_rect, theme.primary));

        if let Some(previous) = previous_primary {
            assert!(!region_has_fg(&term, model_rect, previous));
            assert!(!region_has_fg(&term, workspace_rect, previous));
            assert!(!region_has_fg(&term, footer_rect, previous));
        }
        if let Some(previous) = previous_selection {
            assert!(!region_has_bg(&term, selected_rect, previous));
        }
    }
    assert_eq!(colors.len(), 4);
    for i in 1..colors.len() {
        assert_ne!(colors[0], colors[i], "AMOLED accents must be distinct");
    }
}

#[test]
fn workspace_path_truncates_middle_and_preserves_full_state_path() {
    let dir = tempdir().unwrap();
    let long = dir
        .path()
        .join("very-long-project-name-with-many-nested-folders-for-testing");
    fs::create_dir_all(&long).unwrap();
    let themes = dir.path().join("themes");
    fs::create_dir_all(&themes).unwrap();
    let tm = ThemeManager::load(&themes);
    let mut state = UiState::new(
        chaty::config::AppConfig::default(),
        chaty::clipboard::ClipboardService::new(ClipboardProviderPref::Auto, false).diagnostics(),
        tm.list(),
    );
    state.screen = Screen::Main;
    state.workspace.set_workspace(&long).unwrap();
    let full = state.workspace.root.to_string_lossy().to_string();
    let theme = tm.resolve_with_accent("amoled", AmoledAccent::Blue, ColorMode::Truecolor);
    let mut term = Terminal::new(TestBackend::new(72, 18)).unwrap();
    term.draw(|f| render_app(f, &mut state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();
    let txt = buffer_text(&term);
    assert!(txt.contains('…'), "long path should use middle ellipsis");
    assert!(
        txt.contains("very-long-project-name"),
        "project name should remain visible"
    );
    assert_eq!(state.workspace.root.to_string_lossy(), full);
}

#[tokio::test]
async fn sidebar_keyboard_and_mouse_selection_open_existing_conversation() {
    let dir = tempdir().unwrap();
    let paths = test_paths(dir.path());
    let mut app = AppRuntime::bootstrap(paths).unwrap();
    restore_terminal_modes();
    app.state.screen = Screen::Main;
    app.state.auth = AuthFlowState::Authenticated {
        email: Some("test@example.com".into()),
        plan_type: Some("Plus".into()),
        workspace_name: Some("Test".into()),
    };
    app.state.config.appearance.mouse_enabled = true;
    for (idx, title) in ["First chat", "Second chat"].iter().enumerate() {
        let conv = Conversation {
            id: format!("native-{idx}"),
            source: ConversationSource::Native,
            title: (*title).into(),
            title_manual: true,
            auto_named: false,
            model: None,
            provider: None,
            archived: false,
            bookmarked: false,
            continued_from_id: None,
            import_batch_id: None,
            created_at: 300 - idx as i64,
            updated_at: 300 - idx as i64,
            metadata_json: None,
        };
        app.storage.upsert_conversation(&conv).unwrap();
    }
    app.state.conversations = app
        .storage
        .list_conversations(None, true, false, 200, 0)
        .unwrap();
    app.state.focus = MainFocus::Sidebar;
    app.state.sidebar_selected = 0;
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
        .await;
    assert_eq!(app.state.sidebar_selected, 1);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(
        app.state
            .active_conversation
            .as_ref()
            .map(|c| c.id.as_str()),
        Some("native-1")
    );

    let theme = ThemeManager::load(&app.paths.themes_dir).resolve_with_accent(
        "amoled",
        AmoledAccent::Blue,
        ColorMode::Truecolor,
    );
    let mut term = Terminal::new(TestBackend::new(110, 30)).unwrap();
    term.draw(|f| render_app(f, &mut app.state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();
    let rect = app
        .state
        .layout
        .sidebar_items
        .first()
        .map(|(_, r)| *r)
        .unwrap();
    app.state.focus = MainFocus::Sidebar;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.x,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    })
    .await;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: rect.x,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    })
    .await;
    assert_eq!(
        app.state
            .active_conversation
            .as_ref()
            .map(|c| c.id.as_str()),
        Some("native-0")
    );
    assert_eq!(app.state.sidebar_selected, 0);
}

#[test]
fn malformed_opencode_data_is_ignored() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("bad.db");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT NOT NULL);
         CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER, time_archived INTEGER, model TEXT);
         CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
         CREATE TABLE part (id TEXT, message_id TEXT, time_created INTEGER, data TEXT);
         INSERT INTO session VALUES ('s','p','/missing','Broken','not-a-number',1,NULL,NULL);",
    )
    .unwrap();
    conn.close().unwrap();
    let found = discover_sessions_from_db(&db, dir.path()).unwrap();
    assert!(found.is_empty());
    let msgs = load_session_messages_from_db(&db, "s").unwrap();
    assert!(msgs.is_empty());
}

#[tokio::test]
async fn opencode_refresh_runs_in_background_with_loading_state() {
    let dir = tempdir().unwrap();
    let paths = test_paths(dir.path());
    let mut app = AppRuntime::bootstrap(paths).unwrap();
    restore_terminal_modes();
    app.state.screen = Screen::Main;
    app.state.sidebar_filter = chaty::ui::SidebarFilter::OpenCode;

    app.refresh_opencode_sessions();
    assert!(app.state.loading_opencode);
    app.pump_events_for_test(500).await;
    assert!(!app.state.loading_opencode);
    assert!(app.state.opencode_sessions.is_empty());
}

#[test]
fn opencode_conversation_metadata_is_read_only_and_distinct() {
    let dir = tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    let other = dir.path().join("other-workspace");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&other).unwrap();
    let db = dir.path().join("opencode.db");
    create_opencode_db(&db, &workspace, &other);
    let sessions = discover_sessions_from_db(&db, &workspace).unwrap();
    let session = sessions.iter().find(|s| s.id == "ses1").unwrap();
    let conv = chaty::opencode::session_to_conversation(session, 3);
    assert_eq!(conv.id, "opencode:ses1");
    assert_eq!(conv.source, ConversationSource::Imported);
    assert_eq!(conv.provider.as_deref(), Some("opencode"));
    let meta: serde_json::Value =
        serde_json::from_str(conv.metadata_json.as_deref().unwrap()).unwrap();
    assert_eq!(meta["source_kind"], "opencode");
    assert_eq!(meta["read_only"], true);
    assert_eq!(meta["opencode_session_id"], "ses1");

    let msg = Message {
        id: "seed".into(),
        conversation_id: "native-1".into(),
        seq: 0,
        role: MessageRole::System,
        content: "context".into(),
        raw_markdown: "context".into(),
        model: None,
        tool_name: None,
        tool_server: None,
        tool_status: None,
        mcp_app_uri: None,
        created_at: 1,
    };
    assert_ne!(msg.id, conv.id);
}
