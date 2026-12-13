use std::path::Path;

use chaty::app::AppRuntime;
use chaty::codex::{CodexClient, CodexEvent};
use chaty::domain::{AuthFlowState, AuthStatus};
use chaty::security::AppPaths;
use chaty::theme::{EffectiveColorDepth, ThemeManager};
use chaty::ui::{Screen, render_app};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::tempdir;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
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

#[tokio::test]
async fn browser_oauth_syncs_auth_state_top_bar_and_message_submission() {
    let dir = tempdir().unwrap();
    let paths = test_paths(dir.path());
    let mock_js = dir.path().join("mock-browser-auth.mjs");
    std::fs::write(
        &mock_js,
        r#"
import readline from 'node:readline';
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const send = (obj) => process.stdout.write(JSON.stringify(obj) + '\n');
let authed = false;
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    send({ id: msg.id, result: { codexHome: '/tmp/mock', platformFamily: 'unix', platformOs: 'linux', userAgent: 'mock/0.2' } });
  } else if (msg.method === 'account/read') {
    if (authed) {
      send({ id: msg.id, result: { account: { type: 'chatgpt', email: 'alex@example.com', planType: 'plus' }, requiresOpenaiAuth: true } });
    } else {
      send({ id: msg.id, result: { account: null, requiresOpenaiAuth: true } });
    }
  } else if (msg.method === 'account/login/start') {
    const loginId = 'login-browser-1';
    send({ id: msg.id, result: { type: 'chatgpt', loginId, authUrl: 'https://auth.openai.com/oauth/authorize?state=ok' } });
    // Simulate real Codex App Server v2 notification sequence:
    // 1. account/updated with ONLY authMode/planType (NO nested account object!)
    // 2. account/login/completed
    setTimeout(() => {
      authed = true;
      send({ method: 'account/updated', params: { authMode: 'chatgpt', planType: 'plus' } });
      send({ method: 'account/login/completed', params: { loginId, success: true, error: null } });
    }, 60);
  } else if (msg.method === 'model/list') {
    send({ id: msg.id, result: { data: [{ id: 'gpt-5', model: 'gpt-5', displayName: 'GPT-5', hidden: false, isDefault: true, supportedReasoningEfforts: [] }], nextCursor: null } });
  } else if (msg.method === 'account/rateLimits/read') {
    send({ id: msg.id, result: { rateLimits: { limitId: 'codex', primary: { usedPercent: 10, windowDurationMins: 60, resetsAt: 1899999999 } } } });
  } else if (msg.method === 'thread/list') {
    send({ id: msg.id, result: { data: [], nextCursor: null } });
  } else if (msg.method === 'mcpServerStatus/list') {
    send({ id: msg.id, result: { data: [], nextCursor: null } });
  } else if (msg.method === 'thread/start') {
    send({ id: msg.id, result: { thread: { id: 'thread-auth-1', preview: 'hello', createdAt: 1700000000, modelProvider: 'openai' } } });
  } else if (msg.method === 'thread/name/set') {
    send({ id: msg.id, result: {} });
  } else if (msg.method === 'turn/start') {
    send({ id: msg.id, result: { turn: { id: 'turn-auth-1', status: 'inProgress', items: [] } } });
    send({ method: 'item/agentMessage/delta', params: { threadId: 'thread-auth-1', turnId: 'turn-auth-1', itemId: 'item-1', delta: 'Authenticated reply!' } });
    send({ method: 'turn/completed', params: { threadId: 'thread-auth-1', turn: { id: 'turn-auth-1', status: 'completed', items: [] } } });
  }
});
"#,
    )
    .unwrap();

    let (client, rx) =
        CodexClient::spawn_command(Path::new("node"), &[mock_js.to_string_lossy().to_string()])
            .await
            .unwrap();
    client.initialize().await.unwrap();

    let mut app = AppRuntime::bootstrap(paths).unwrap();
    app.attach_client_for_test(client.clone(), rx, "/tmp/mock", "mock/0.2");

    // Initial unauthenticated state: cannot enter Screen::Main without authentication
    let initial = client.account_read(false).await.unwrap();
    assert_eq!(initial, AuthStatus::Unauthenticated);
    app.apply_internal_action(chaty::app::InternalAction::AccountVerified(Ok(initial)))
        .await;
    assert_eq!(app.state.auth, AuthFlowState::Unauthenticated);
    app.state.screen = Screen::Main;
    app.handle_key(key(KeyCode::Char('x'))).await;
    assert_eq!(
        app.state.screen,
        Screen::Welcome,
        "Unauthenticated user must not remain in Screen::Main"
    );

    // User presses '1' on Welcome screen -> immediately transitions to StartingLogin, then WaitingForBrowser
    app.handle_key(key(KeyCode::Char('1'))).await;
    assert!(
        matches!(
            app.state.auth,
            AuthFlowState::StartingLogin | AuthFlowState::WaitingForBrowser { .. }
        ),
        "UI must immediately transition into login progress state"
    );

    // Pump background OAuth notifications & verification account/read
    app.pump_events_for_test(350).await;

    assert!(
        app.state.auth.is_authenticated(),
        "Expected Authenticated after account/updated + login/completed + account/read, got {:?}",
        app.state.auth
    );
    assert_eq!(app.state.screen, Screen::Main);
    assert_eq!(app.state.selected_model.as_deref(), Some("gpt-5"));

    // Top bar must display SIGNED IN (never "Not signed in")
    let mgr = ThemeManager::load(&app.paths.themes_dir);
    let theme = mgr.resolve("amoled", chaty::config::ColorMode::Truecolor);
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| render_app(f, &mut app.state, &theme, EffectiveColorDepth::Truecolor))
        .unwrap();
    let rendered = format!("{:?}", term.backend().buffer());
    assert!(rendered.contains("SIGNED IN"));
    assert!(!rendered.contains("NOT SIGNED IN"));

    // Sending a message immediately works and must NOT request another login
    app.send_user_message("Hello after login".into()).await;
    app.pump_events_for_test(200).await;
    assert_eq!(app.state.screen, Screen::Main);
    assert!(
        app.state
            .messages
            .iter()
            .any(|m| m.raw_markdown.contains("Authenticated reply!")),
        "Expected model response without second sign-in"
    );

    client.shutdown().await;
}

#[tokio::test]
async fn login_cancellation_failure_expiration_and_model_error_states() {
    let dir = tempdir().unwrap();
    let paths = test_paths(dir.path());
    let mock_js = dir.path().join("mock-auth-edge.mjs");
    std::fs::write(
        &mock_js,
        r#"
import readline from 'node:readline';
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const send = (obj) => process.stdout.write(JSON.stringify(obj) + '\n');
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    send({ id: msg.id, result: { codexHome: '/tmp/mock', platformFamily: 'unix', platformOs: 'linux', userAgent: 'mock/0.2' } });
  } else if (msg.method === 'account/login/start') {
    send({ id: msg.id, result: { type: 'chatgpt', loginId: 'lid-cancel', authUrl: 'https://auth.openai.com/oauth/authorize?s=1' } });
  } else if (msg.method === 'account/login/cancel') {
    send({ id: msg.id, result: { status: 'canceled' } });
  } else if (msg.method === 'account/read') {
    send({ id: msg.id, result: { account: null, requiresOpenaiAuth: true } });
  }
});
"#,
    )
    .unwrap();

    let (client, rx) =
        CodexClient::spawn_command(Path::new("node"), &[mock_js.to_string_lossy().to_string()])
            .await
            .unwrap();
    client.initialize().await.unwrap();

    let mut app = AppRuntime::bootstrap(paths).unwrap();
    app.attach_client_for_test(client.clone(), rx, "/tmp/mock", "mock/0.2");
    app.state.set_auth(AuthFlowState::Unauthenticated);

    // 1. Start login and cancel with Esc
    app.handle_key(key(KeyCode::Char('1'))).await;
    app.pump_events_for_test(80).await;
    assert!(matches!(
        app.state.auth,
        AuthFlowState::WaitingForBrowser { .. }
    ));
    app.handle_key(key(KeyCode::Esc)).await;
    assert_eq!(app.state.auth, AuthFlowState::Unauthenticated);
    assert_eq!(app.state.screen, Screen::Welcome);

    // 2. Failed browser authorization
    app.handle_codex_event(CodexEvent::LoginCompleted {
        login_id: Some("lid-fail".into()),
        success: false,
        error: Some("Authorization denied by user".into()),
    })
    .await;
    assert!(matches!(
        app.state.auth,
        AuthFlowState::AuthenticationError(_)
    ));

    // 3. Runtime disconnection during login
    app.state.set_auth(AuthFlowState::WaitingForBrowser {
        login_id: "lid-disc".into(),
        auth_url: "https://auth.openai.com/oauth".into(),
        browser_opened: true,
        browser_open_error: None,
    });
    app.handle_codex_event(CodexEvent::Disconnected("EOF".into()))
        .await;
    assert!(!app.state.anim.is_animating());

    // 4. Model loading failure after authentication preserves Authenticated state
    app.state.set_auth(AuthFlowState::Authenticated {
        email: Some("alex@example.com".into()),
        plan_type: Some("plus".into()),
        workspace_name: None,
    });
    app.state.screen = Screen::Main;
    app.apply_internal_action(chaty::app::InternalAction::ModelsLoaded(Err(
        "network timeout".into(),
    )))
    .await;
    assert!(app.state.auth.is_authenticated());
    assert_eq!(
        app.state.model_load_error.as_deref(),
        Some("network timeout")
    );

    // 5. Expired authentication keeps composer draft intact and sends back to Welcome
    app.state
        .set_auth(AuthFlowState::AuthenticationExpired("token expired".into()));
    app.send_user_message("unsent important prompt".into())
        .await;
    assert_eq!(app.state.composer.text(), "unsent important prompt");
    assert_eq!(app.state.screen, Screen::Welcome);

    client.shutdown().await;
}
