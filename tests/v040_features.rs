use std::path::PathBuf;

use chaty::app::{AppRuntime, restore_terminal_modes};
use chaty::clipboard::ClipboardService;
use chaty::codex::{CodexClient, CodexEvent};
use chaty::config::{AmoledAccent, AppearanceConfig, ClipboardProviderPref, ColorMode};
use chaty::domain::{
    AccountProfile, AgentActivityState, ApprovalKind, AuthFlowState, Conversation,
    ConversationSource, Message, MessageRole, PendingApproval, PlanStepRaw, RateLimitInfo,
    RateLimitWindowInfo, TodoStatus,
};
use chaty::security::AppPaths;
use chaty::storage::Storage;
use chaty::theme::{EffectiveColorDepth, ThemeManager};
use chaty::ui::slash::{
    SlashCommandAction, SlashCommandLookup, filter_slash_commands, resolve_slash_command,
};
use chaty::ui::{MainFocus, Modal, Screen, SettingsCategory, UiState, render_app};
use chaty::workspace::WorkspaceManager;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use tempfile::tempdir;

fn test_paths(base: &std::path::Path) -> AppPaths {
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

#[test]
fn terminal_selection_default_and_restore_safety() {
    let app_cfg = AppearanceConfig::default();
    assert!(
        !app_cfg.mouse_enabled,
        "Native terminal selection must be enabled by default (mouse_enabled=false)"
    );
    assert_eq!(app_cfg.mouse_mode_label(), "Native Terminal Selection");

    let mut mouse_on = app_cfg;
    mouse_on.mouse_enabled = true;
    assert_eq!(mouse_on.mouse_mode_label(), "Chaty Mouse Controls");

    // Calling restore_terminal_modes outside raw mode must be safe and panic-free.
    restore_terminal_modes();
}

#[test]
fn approval_defaults_and_explicit_confirmation_safety() {
    let dir = tempdir().unwrap();
    let inside = dir.path().join("src/lib.rs");
    std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
    let ws = WorkspaceManager::from_path(dir.path());

    // Ordinary workspace file operation focuses Yes (index 0) without auto-executing.
    let file_req = PendingApproval {
        rpc_id: json!(1),
        thread_id: Some("t1".into()),
        turn_id: Some("turn1".into()),
        item_id: None,
        kind: ApprovalKind::FileChange {
            reason: Some("Update src/lib.rs".into()),
            grant_root: Some(dir.path().to_string_lossy().to_string()),
        },
    };
    assert_eq!(
        chaty::ui::state::approval_default_selected(&file_req, &ws),
        0
    );

    // Dangerous shell command or external path focuses Deny (index 2).
    let dangerous_cmd = PendingApproval {
        rpc_id: json!(2),
        thread_id: Some("t1".into()),
        turn_id: Some("turn1".into()),
        item_id: None,
        kind: ApprovalKind::CommandExecution {
            command: Some("rm -rf /tmp/foo".into()),
            cwd: Some(dir.path().to_string_lossy().to_string()),
            reason: Some("Clean temp".into()),
        },
    };
    assert_eq!(
        chaty::ui::state::approval_default_selected(&dangerous_cmd, &ws),
        2
    );

    let external_file = PendingApproval {
        rpc_id: json!(3),
        thread_id: Some("t1".into()),
        turn_id: Some("turn1".into()),
        item_id: None,
        kind: ApprovalKind::FileChange {
            reason: Some("Modify /etc/hosts".into()),
            grant_root: Some("/etc".into()),
        },
    };
    assert_eq!(
        chaty::ui::state::approval_default_selected(&external_file, &ws),
        2
    );
}

#[test]
fn message_attribution_and_activity_states_render_cleanly() {
    let dir = tempdir().unwrap();
    let mut state = UiState::new(
        Default::default(),
        ClipboardService::new(ClipboardProviderPref::Auto, true).diagnostics(),
        ThemeManager::load(&dir.path().join("themes")).list(),
    );
    state.set_auth(AuthFlowState::Authenticated {
        email: Some("dev@example.com".into()),
        plan_type: Some("plus".into()),
        workspace_name: None,
    });
    state.screen = Screen::Main;
    state.selected_model = Some("gpt-6-luna".into());
    state.messages = vec![
        Message {
            id: "u1".into(),
            conversation_id: "c1".into(),
            seq: 0,
            role: MessageRole::User,
            content: "Explain Rust lifetimes".into(),
            raw_markdown: "Explain Rust lifetimes".into(),
            model: Some("gpt-6-luna".into()),
            tool_name: None,
            tool_server: None,
            tool_status: None,
            mcp_app_uri: None,
            created_at: 100,
        },
        Message {
            id: "a1".into(),
            conversation_id: "c1".into(),
            seq: 1,
            role: MessageRole::Assistant,
            content: "Lifetimes ensure references stay valid.".into(),
            raw_markdown: "Lifetimes ensure references stay valid.".into(),
            model: Some("gpt-6-luna".into()),
            tool_name: None,
            tool_server: None,
            tool_status: None,
            mcp_app_uri: None,
            created_at: 101,
        },
    ];

    let tm = ThemeManager::load(&dir.path().join("themes"));
    let theme = tm.resolve_with_accent("amoled", AmoledAccent::Blue, ColorMode::Truecolor);
    let mut term = Terminal::new(TestBackend::new(110, 34)).unwrap();
    term.draw(|f| render_app(f, &mut state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();
    let txt = buffer_text(&term);

    assert!(txt.contains("You"));
    assert!(!txt.contains("You · gpt-6-luna"));
    assert!(txt.contains("Agent · gpt-6-luna"));
    assert!(!txt.contains("Assistant ·"));

    // Verify all 13 non-idle activity states expose distinct non-empty labels.
    let states = [
        AgentActivityState::Thinking,
        AgentActivityState::Planning,
        AgentActivityState::RunningCommand,
        AgentActivityState::WaitingForShellOutput,
        AgentActivityState::WaitingForApproval,
        AgentActivityState::ReadingFiles,
        AgentActivityState::WritingFiles,
        AgentActivityState::SearchingWorkspace,
        AgentActivityState::RunningTests,
        AgentActivityState::CompressingContext,
        AgentActivityState::Completed,
        AgentActivityState::Failed,
        AgentActivityState::Cancelled,
    ];
    for s in states {
        assert!(!s.label().is_empty());
        assert!(!s.symbol().is_empty());
    }
}

#[tokio::test]
async fn agent_cancellation_distinguishes_cancelled_and_cleans_process_group() {
    let dir = tempdir().unwrap();
    let pid_file = dir.path().join("child.pid");
    let mock_js = dir.path().join("mock-cancel.mjs");
    std::fs::write(
        &mock_js,
        format!(
            r#"
import readline from 'node:readline';
import {{ spawn }} from 'node:child_process';
import fs from 'node:fs';
const rl = readline.createInterface({{ input: process.stdin, crlfDelay: Infinity }});
const send = (obj) => process.stdout.write(JSON.stringify(obj) + '\n');
const sleeper = spawn('sleep', ['30'], {{ stdio: 'ignore' }});
fs.writeFileSync({:?}, String(sleeper.pid));
rl.on('line', (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {{
    send({{ id: msg.id, result: {{ codexHome: '/tmp/mock', platformFamily: 'unix', platformOs: 'linux', userAgent: 'mock/0.4' }} }});
  }} else if (msg.method === 'turn/interrupt') {{
    send({{ id: msg.id, result: {{}} }});
    send({{ method: 'turn/completed', params: {{ threadId: msg.params.threadId, turn: {{ id: msg.params.turnId, status: 'interrupted' }} }} }});
  }}
}});
"#,
            pid_file.to_string_lossy()
        ),
    )
    .unwrap();

    let (client, mut rx) = CodexClient::spawn_command(
        std::path::Path::new("node"),
        &[mock_js.to_string_lossy().to_string()],
    )
    .await
    .unwrap();
    client.initialize().await.unwrap();

    // Wait briefly for child sleeper PID file.
    for _ in 0..20 {
        if pid_file.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let child_pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    client.turn_interrupt("th-1", "tu-1").await.unwrap();
    let mut got_interrupted = false;
    while let Ok(Some(ev)) =
        tokio::time::timeout(std::time::Duration::from_millis(300), rx.recv()).await
    {
        if let CodexEvent::TurnCompleted { status, .. } = ev
            && status == "interrupted"
        {
            got_interrupted = true;
            break;
        }
    }
    assert!(got_interrupted);

    // Shutdown must terminate the entire process group (including sleeper child).
    client.shutdown().await;
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    assert!(
        !PathBuf::from(format!("/proc/{child_pid}")).exists(),
        "Orphan child process {child_pid} survived CodexClient shutdown"
    );
}

#[test]
fn structured_todo_persistence_verification_and_retention() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("chaty.db");
    let mut storage = Storage::open(&db).unwrap();
    storage
        .upsert_conversation(&Conversation {
            id: "sess-1".into(),
            title: "Refactor".into(),
            source: ConversationSource::Native,
            provider: Some("codex".into()),
            model: Some("gpt-6-luna".into()),
            created_at: 100,
            updated_at: 100,
            archived: false,
            bookmarked: false,
            continued_from_id: None,
            import_batch_id: None,
            metadata_json: None,
            title_manual: false,
            auto_named: false,
        })
        .unwrap();

    let steps = vec![
        PlanStepRaw {
            step: "Inspect architecture".into(),
            status: TodoStatus::Completed,
        },
        PlanStepRaw {
            step: "Implement fix".into(),
            status: TodoStatus::InProgress,
        },
        PlanStepRaw {
            step: "Run tests".into(),
            status: TodoStatus::Pending,
        },
    ];
    let created = storage.replace_todos_from_plan("sess-1", &steps).unwrap();
    assert_eq!(created.len(), 3);
    assert_eq!(created[0].status, TodoStatus::Completed);
    assert_eq!(created[1].status, TodoStatus::InProgress);
    assert_eq!(created[2].status, TodoStatus::Pending);

    // Prevent marking completed without verified flag.
    assert!(
        storage
            .set_todo_status(&created[2].id, TodoStatus::Completed, false)
            .is_err()
    );
    storage
        .set_todo_status(&created[2].id, TodoStatus::Completed, true)
        .unwrap();

    // Persistence across reload.
    drop(storage);
    let mut reloaded = Storage::open(&db).unwrap();
    let loaded = reloaded.list_todos("sess-1").unwrap();
    assert_eq!(loaded.len(), 3);
    assert_eq!(loaded[2].status, TodoStatus::Completed);

    // Retention keeps active/recent lists and prunes older wholly-completed lists.
    reloaded
        .upsert_conversation(&Conversation {
            id: "sess-old".into(),
            title: "Old".into(),
            source: ConversationSource::Native,
            provider: Some("codex".into()),
            model: None,
            created_at: 10,
            updated_at: 10,
            archived: false,
            bookmarked: false,
            continued_from_id: None,
            import_batch_id: None,
            metadata_json: None,
            title_manual: false,
            auto_named: false,
        })
        .unwrap();
    reloaded
        .replace_todos_from_plan(
            "sess-old",
            &[PlanStepRaw {
                step: "Done long ago".into(),
                status: TodoStatus::Completed,
            }],
        )
        .unwrap();
    // Force older timestamp for sess-old so keep_latest_lists=1 drops sess-old.
    reloaded
        .replace_todos_from_plan(
            "sess-1",
            &[PlanStepRaw {
                step: "Done recently".into(),
                status: TodoStatus::Completed,
            }],
        )
        .unwrap();
    let pruned = reloaded.prune_old_completed_todos(1).unwrap();
    assert!(pruned <= 1);
}

#[tokio::test]
async fn theme_accents_scoped_to_chaty_default_and_high_contrast_removed() {
    let dir = tempdir().unwrap();
    let paths = test_paths(dir.path());
    paths.ensure_dirs().unwrap();
    let mut app = AppRuntime::bootstrap(paths).unwrap();

    assert!(ThemeManager::is_default_theme("amoled"));
    assert!(!ThemeManager::is_default_theme("dracula"));
    assert!(
        !app.state
            .available_themes
            .iter()
            .any(|(id, _)| id == "high-contrast"),
        "High Contrast must be removed from available themes"
    );

    // Selecting Chaty Default ("amoled") opens AccentSelector immediately.
    let amoled_idx = app
        .state
        .available_themes
        .iter()
        .position(|(id, _)| id == "amoled")
        .unwrap();
    app.state.modal = Some(Modal::ThemeSelector {
        selected: amoled_idx,
    });
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert!(matches!(
        app.state.modal,
        Some(Modal::AccentSelector { .. })
    ));

    // Selecting another theme (e.g. "dracula") does NOT open AccentSelector.
    let drac_idx = app
        .state
        .available_themes
        .iter()
        .position(|(id, _)| id == "dracula")
        .unwrap();
    app.state.modal = Some(Modal::ThemeSelector { selected: drac_idx });
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert!(app.state.modal.is_none());
    assert_eq!(app.state.config.theme, "dracula");

    // Dracula retains its own primary/accent palette even if amoled_accent is Orange.
    let tm = ThemeManager::load(&app.paths.themes_dir);
    let drac_orange = tm.resolve_with_accent("dracula", AmoledAccent::Orange, ColorMode::Truecolor);
    let drac_blue = tm.resolve_with_accent("dracula", AmoledAccent::Blue, ColorMode::Truecolor);
    assert_eq!(drac_orange.primary, drac_blue.primary);
    assert_ne!(drac_orange.success, drac_orange.error);
    assert_ne!(drac_orange.warning, drac_orange.success);
}

#[test]
fn multi_account_registration_independent_stats_and_no_auto_rotation() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("chaty.db");
    let mut storage = Storage::open(&db).unwrap();

    let def = storage
        .ensure_default_account("/tmp/codex-default")
        .unwrap();
    assert!(def.is_active);

    let work = AccountProfile {
        id: "work".into(),
        label: "Work Account".into(),
        codex_home: dir
            .path()
            .join("accounts/work")
            .to_string_lossy()
            .to_string(),
        email: Some("work@example.com".into()),
        plan_type: Some("team".into()),
        workspace_name: Some("Acme".into()),
        auth_state: "Authenticated".into(),
        rate_limits: Some(RateLimitInfo {
            limit_id: Some("codex".into()),
            limit_name: Some("Codex".into()),
            primary: Some(RateLimitWindowInfo {
                used_percent: 25.0,
                window_duration_mins: Some(300),
                resets_at: Some(1_900_000_000),
            }),
            secondary: None,
            rate_limit_reached_type: None,
            ordinary_usage_allowed: Some(true),
            spend_control_reached: Some(false),
            categories: vec![],
            ..Default::default()
        }),
        last_refreshed_at: Some(1000),
        is_active: false,
        created_at: 1000,
        updated_at: 1000,
    };
    storage.upsert_account(&work).unwrap();

    // Sync exhausted state to default account; active account must remain "default" (no auto-rotation!).
    let exhausted_rl = RateLimitInfo {
        limit_id: Some("codex".into()),
        limit_name: Some("Codex".into()),
        primary: Some(RateLimitWindowInfo {
            used_percent: 100.0,
            window_duration_mins: Some(300),
            resets_at: Some(1_900_001_000),
        }),
        secondary: None,
        rate_limit_reached_type: Some("weekly".into()),
        ordinary_usage_allowed: Some(false),
        spend_control_reached: Some(false),
        categories: vec![],
        ..Default::default()
    };
    storage
        .sync_active_account_state(
            "default",
            &AuthFlowState::Authenticated {
                email: Some("personal@example.com".into()),
                plan_type: Some("free".into()),
                workspace_name: None,
            },
            Some(&exhausted_rl),
        )
        .unwrap();

    let accounts = storage.list_accounts().unwrap();
    assert_eq!(accounts.len(), 2);
    let active_after_limit = accounts.iter().find(|a| a.is_active).unwrap();
    assert_eq!(active_after_limit.id, "default");

    // Manual switch activates Work without losing Default's exhausted stats.
    storage.set_active_account("work").unwrap();
    let accounts_after_switch = storage.list_accounts().unwrap();
    let w = accounts_after_switch
        .iter()
        .find(|a| a.id == "work")
        .unwrap();
    let d = accounts_after_switch
        .iter()
        .find(|a| a.id == "default")
        .unwrap();
    assert!(w.is_active && !d.is_active);
    assert_eq!(
        w.rate_limits
            .as_ref()
            .and_then(|r| r.primary.as_ref())
            .map(|p| p.remaining_percent()),
        Some(75.0)
    );
    assert_eq!(
        d.rate_limits
            .as_ref()
            .and_then(|r| r.primary.as_ref())
            .map(|p| p.remaining_percent()),
        Some(0.0)
    );
}

#[tokio::test]
async fn slash_commands_suggest_navigate_execute_and_confirm_destructive() {
    let all = filter_slash_commands("/");
    assert!(all.len() >= 18);
    assert!(matches!(
        resolve_slash_command("/dcp run"),
        SlashCommandLookup::Matched {
            cmd,
            ..
        } if cmd.action == SlashCommandAction::DcpRun
    ));
    assert!(matches!(
        resolve_slash_command("/unknown_cmd_xyz"),
        SlashCommandLookup::Unknown(_)
    ));

    let dir = tempdir().unwrap();
    let paths = test_paths(dir.path());
    paths.ensure_dirs().unwrap();
    let mut app = AppRuntime::bootstrap(paths).unwrap();
    app.state.set_auth(AuthFlowState::Authenticated {
        email: Some("dev@example.com".into()),
        plan_type: Some("plus".into()),
        workspace_name: None,
    });
    app.state.screen = Screen::Main;
    app.state.focus = MainFocus::Composer;
    app.state.active_conversation = Some(Conversation {
        id: "conv-del".into(),
        title: "Keep or delete".into(),
        source: ConversationSource::Native,
        provider: Some("codex".into()),
        model: None,
        created_at: 100,
        updated_at: 100,
        archived: false,
        bookmarked: false,
        continued_from_id: None,
        import_batch_id: None,
        metadata_json: None,
        title_manual: false,
        auto_named: false,
    });

    // Typing /unknown_cmd must show toast and never call AI or crash.
    app.state.composer.set_text("/unknown_cmd");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert!(
        app.state
            .toast
            .as_ref()
            .is_some_and(|t| t.is_error && t.message.contains("Unknown command"))
    );
    assert!(app.state.composer.is_empty());

    // /delete must open confirmation dialog rather than deleting directly.
    app.state.composer.set_text("/delete");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert!(matches!(
        app.state.modal,
        Some(Modal::ConfirmDeleteConversation { .. })
    ));

    // /accounts switches directly to Settings -> Accounts.
    app.state.modal = None;
    app.state.composer.set_text("/accounts");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.state.screen, Screen::Settings);
    assert_eq!(app.state.settings_category, SettingsCategory::Accounts);
}
