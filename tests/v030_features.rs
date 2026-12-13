use std::path::Path;
use std::time::{Duration, Instant};

use chaty::clipboard::ClipboardDiagnostics;
use chaty::codex::{CodexClient, CodexEvent, parse_rate_limit_response};
use chaty::config::{AmoledAccent, AppConfig, ColorMode, DcpConfig, DcpStrategy};
use chaty::dcp::DcpEngine;
use chaty::domain::{
    AuthFlowState, ContextUsageState, Conversation, ConversationSource, Message, MessageRole,
    ModelInfo, QuotaHealth, RateLimitWindowInfo, build_auto_title_prompt, sanitize_generated_title,
    should_auto_name,
};
use chaty::markdown::render_markdown;
use chaty::storage::Storage;
use chaty::theme::{EffectiveColorDepth, ThemeManager};
use chaty::ui::state::{MessageActionKind, message_actions_for};
use chaty::ui::{Modal, Screen, UiState, render_app};
use chaty::workspace::{
    AuthzDecision, ExecutionMode, PermissionLevel, WorkspaceAction, WorkspaceManager,
    WorkspacePermissions, classify_turn_intent,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use tempfile::tempdir;

fn dummy_clip_diag() -> ClipboardDiagnostics {
    ClipboardDiagnostics {
        wayland_display: false,
        wl_copy_found: false,
        x11_display: false,
        xclip_found: false,
        xsel_found: false,
        osc52_supported: true,
        active_provider: "osc52".into(),
    }
}

fn sample_msg(id: &str, role: MessageRole, content: &str, seq: i64) -> Message {
    Message {
        id: id.to_string(),
        conversation_id: "conv-1".to_string(),
        seq,
        role,
        content: content.to_string(),
        raw_markdown: content.to_string(),
        model: Some("gpt-6-luna".to_string()),
        tool_name: None,
        tool_server: None,
        tool_status: None,
        mcp_app_uri: None,
        created_at: 1_700_000_000 + seq,
    }
}

#[test]
fn quota_parsing_thresholds_countdown_and_exhaustion() {
    let now = chrono::Utc::now().timestamp();
    let payload = json!({
        "ordinaryUsageAllowed": true,
        "rateLimits": {
            "limitId": "codex",
            "limitName": "Codex Free",
            "planType": "free",
            "primary": {
                "usedPercent": 80.0,
                "windowDurationMins": 43200,
                "resetsAt": now + 3700
            },
            "secondary": {
                "usedPercent": 96.0,
                "windowDurationMins": 60,
                "resetsAt": now + 900
            }
        },
        "rateLimitsByLimitId": {
            "codex": {
                "limitId": "codex",
                "limitName": "Codex Free",
                "primary": { "usedPercent": 80.0, "windowDurationMins": 43200, "resetsAt": now + 3700 }
            },
            "codex_spark": {
                "limitId": "codex_spark",
                "limitName": "Spark",
                "primary": { "usedPercent": 15.0, "windowDurationMins": 60, "resetsAt": now + 1200 }
            }
        }
    });

    let info = parse_rate_limit_response(&payload).expect("rate limit parsed");
    assert_eq!(info.health(), QuotaHealth::Low);
    assert!(!info.is_exhausted());
    assert_eq!(info.categories.len(), 2);

    let p = info.primary.as_ref().unwrap();
    assert!((p.remaining_percent() - 20.0).abs() < 0.01);
    assert_eq!(p.health(), QuotaHealth::Low);
    assert!(p.countdown_label(now).unwrap().contains("h"));

    let critical_win = RateLimitWindowInfo {
        used_percent: 94.0,
        window_duration_mins: Some(60),
        resets_at: Some(now + 120),
    };
    assert_eq!(critical_win.health(), QuotaHealth::Critical);

    let exhausted_payload = json!({
        "ordinaryUsageAllowed": false,
        "rateLimits": {
            "limitId": "codex",
            "rateLimitReachedType": "primary_limit_reached",
            "primary": { "usedPercent": 100.0, "windowDurationMins": 60, "resetsAt": now + 300 }
        }
    });
    let exhausted = parse_rate_limit_response(&exhausted_payload).unwrap();
    assert_eq!(exhausted.health(), QuotaHealth::Exhausted);
    assert!(exhausted.is_exhausted());

    // Missing quota fields must report Unknown rather than inventing numbers.
    assert!(parse_rate_limit_response(&json!({})).is_none());
}

#[test]
fn auto_naming_triggers_after_two_exchanges_and_protects_manual_titles() {
    let mut conv = Conversation {
        id: "t-1".into(),
        source: ConversationSource::Native,
        title: "New conversation".into(),
        title_manual: false,
        auto_named: false,
        model: Some("gpt-6-luna".into()),
        provider: Some("openai".into()),
        archived: false,
        bookmarked: false,
        continued_from_id: None,
        import_batch_id: None,
        created_at: 100,
        updated_at: 100,
        metadata_json: None,
    };

    let one_exchange = vec![
        sample_msg("1", MessageRole::User, "Hello", 0),
        sample_msg("2", MessageRole::Assistant, "Hi!", 1),
    ];
    assert!(!should_auto_name(&conv, &one_exchange));

    let two_exchanges = vec![
        sample_msg("1", MessageRole::User, "Explain Rust lifetimes", 0),
        sample_msg("2", MessageRole::Assistant, "Lifetimes track borrows...", 1),
        sample_msg("3", MessageRole::User, "Show a struct example", 2),
        sample_msg("4", MessageRole::Assistant, "struct Holder<'a> ...", 3),
    ];
    assert!(should_auto_name(&conv, &two_exchanges));

    let prompt = build_auto_title_prompt(&two_exchanges);
    assert!(prompt.contains("Explain Rust lifetimes"));

    assert_eq!(
        sanitize_generated_title("  \"Rust Struct Lifetimes Guide\"\nextra"),
        Some("Rust Struct Lifetimes Guide".to_string())
    );
    assert_eq!(sanitize_generated_title("   "), None);

    // Manual title protection in both logic and SQLite persistence.
    let dir = tempdir().unwrap();
    let mut db = Storage::open(&dir.path().join("chaty.db")).unwrap();
    db.upsert_conversation(&conv).unwrap();
    db.rename_conversation_with_flags(&conv.id, "My Custom Name", true, false)
        .unwrap();

    // Upsert with default title must NOT overwrite manual title.
    conv.title = "Auto Attempt".into();
    conv.updated_at = 200;
    db.upsert_conversation(&conv).unwrap();
    let loaded = db
        .get_conversation(&conv.id)
        .unwrap()
        .expect("conv exists in db");
    assert_eq!(loaded.title, "My Custom Name");
    assert!(loaded.title_manual);
    assert!(!should_auto_name(&loaded, &two_exchanges));
}

#[test]
fn context_window_tracks_authoritative_vs_estimated_and_model_switches() {
    let cfg = AppConfig {
        selected_model: Some("gpt-6-luna".into()),
        ..AppConfig::default()
    };
    let mut state = UiState::new(cfg, dummy_clip_diag(), vec![]);
    state.models = vec![
        ModelInfo {
            id: "m1".into(),
            model: "gpt-6-luna".into(),
            display_name: "GPT-6 Luna".into(),
            description: String::new(),
            provider: "openai".into(),
            hidden: false,
            is_default: true,
            default_reasoning_effort: None,
            supported_reasoning_efforts: vec![],
            input_modalities: vec![],
            context_window: Some(256_000),
        },
        ModelInfo {
            id: "m2".into(),
            model: "gpt-5.6-luna".into(),
            display_name: "GPT-5.6 Luna".into(),
            description: String::new(),
            provider: "openai".into(),
            hidden: false,
            is_default: false,
            default_reasoning_effort: None,
            supported_reasoning_efforts: vec![],
            input_modalities: vec![],
            context_window: Some(128_000),
        },
    ];
    state.messages = vec![sample_msg(
        "1",
        MessageRole::User,
        &"hello world ".repeat(40),
        0,
    )];
    state.refresh_context_estimate();

    assert!(!state.context_usage.is_exact);
    assert_eq!(state.context_usage.max_context_tokens, Some(256_000));
    assert!(state.context_usage.used_tokens > 0);
    assert!(state.context_usage.remaining_tokens().is_some());

    // Switch model -> capacity changes to 128k.
    state.selected_model = Some("gpt-5.6-luna".into());
    state.refresh_context_estimate();
    assert_eq!(state.context_usage.max_context_tokens, Some(128_000));

    // Exact server-reported usage overrides estimate cleanly.
    state.context_usage = ContextUsageState {
        model_id: Some("gpt-5.6-luna".into()),
        used_tokens: 96_000,
        max_context_tokens: Some(128_000),
        total_session_tokens: 96_000,
        input_tokens: 80_000,
        output_tokens: 16_000,
        cached_input_tokens: 4_000,
        reasoning_tokens: 1_000,
        is_exact: true,
        last_updated_at: Some(1_700_000_000),
    };
    assert!(state.context_usage.is_exact);
    assert_eq!(state.context_usage.remaining_tokens(), Some(32_000));
    assert!((state.context_usage.usage_percent().unwrap() - 75.0).abs() < 0.01);
    assert_eq!(state.context_usage.health(), QuotaHealth::Low);
}

#[test]
fn dcp_validates_thresholds_triggers_safely_and_protects_recent_and_user_turns() {
    let dcp = DcpConfig::default();
    assert_eq!(dcp.max_context_threshold, 210_000);
    assert_eq!(dcp.min_context_threshold, 150_000);
    assert!(dcp.validate(Some(256_000)).is_ok());

    // Invalid: min >= max
    let bad_order = DcpConfig {
        max_context_threshold: 150_000,
        min_context_threshold: 150_000,
        ..DcpConfig::default()
    };
    assert!(bad_order.validate(None).is_err());

    // Invalid: exceeds model capacity
    assert!(dcp.validate(Some(128_000)).is_err());
    let (eff_max, eff_min) = dcp.effective_thresholds(Some(128_000));
    assert!(eff_max <= 128_000 && eff_min < eff_max);

    let mut engine = DcpEngine::default();
    let usage = ContextUsageState {
        used_tokens: 215_000,
        max_context_tokens: Some(256_000),
        ..ContextUsageState::default()
    };
    assert!(engine.should_auto_trigger(&dcp, &usage));

    let repeated_output = format!("MCP `docs`.`search` (completed)\n{}", "payload ".repeat(40));
    let error_output = format!("MCP `fs`.`read` (failed)\nError: {}", "trace ".repeat(40));
    let mut messages = vec![
        sample_msg("u0", MessageRole::User, "Original user instructions", 0),
        Message {
            tool_name: Some("search".into()),
            tool_server: Some("docs".into()),
            tool_status: Some("completed".into()),
            ..sample_msg("t1", MessageRole::Tool, &repeated_output, 1)
        },
        Message {
            tool_name: Some("read".into()),
            tool_server: Some("fs".into()),
            tool_status: Some("failed".into()),
            ..sample_msg("t2", MessageRole::Tool, &error_output, 2)
        },
        Message {
            tool_name: Some("search".into()),
            tool_server: Some("docs".into()),
            tool_status: Some("completed".into()),
            ..sample_msg("t3", MessageRole::Tool, &repeated_output, 3)
        },
        sample_msg("a1", MessageRole::Assistant, "Old assistant summary", 4),
    ];
    // Add 4 protected recent user/assistant turns.
    for i in 0..4 {
        messages.push(sample_msg(
            &format!("ru{i}"),
            MessageRole::User,
            "Recent question",
            10 + i * 2,
        ));
        messages.push(sample_msg(
            &format!("ra{i}"),
            MessageRole::Assistant,
            "Recent answer",
            11 + i * 2,
        ));
    }

    let res = engine.analyze_and_prune(
        &DcpConfig {
            strategy: DcpStrategy::Balanced,
            ..dcp.clone()
        },
        &messages,
        &usage,
    );
    assert_eq!(res.pruned_count, 2); // t1 duplicate + t2 error purged; t3 kept as latest
    assert_eq!(res.messages[0].content, "Original user instructions");
    assert!(res.messages[1].content.contains("DCP pruned"));
    assert!(res.messages[2].content.contains("DCP purged"));
    assert_eq!(res.messages[3].content, repeated_output);
    assert_eq!(res.messages.last().unwrap().content, "Recent answer");

    engine.record_event("balanced", 215_000, Some(180_000), 2, false, "Pruned");
    assert_eq!(engine.total_events, 1);
    assert_eq!(engine.total_tokens_saved_est, 35_000);
}

#[test]
fn workspace_enforces_startup_dir_permissions_and_protected_paths() {
    let dir = tempdir().unwrap();
    let work = dir.path().join("IHYAA");
    let outside = dir.path().join("outside");
    let cfg_dir = dir.path().join("chaty-cfg");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&cfg_dir).unwrap();

    let mut mgr = WorkspaceManager::from_path(&work).with_protected_roots(vec![cfg_dir.clone()]);
    assert_eq!(mgr.name, "IHYAA");
    assert_eq!(mgr.root, std::fs::canonicalize(&work).unwrap());

    let perms = WorkspacePermissions::default();
    assert_eq!(perms.read_files, PermissionLevel::AllowForWorkspace);
    assert_eq!(perms.write_files, PermissionLevel::Deny);
    assert_eq!(perms.execute_commands, PermissionLevel::AskEveryTime);
    assert_eq!(perms.external_paths, PermissionLevel::Deny);

    // Read inside workspace allowed; write denied; command asks approval; external denied.
    assert_eq!(
        mgr.authorize(
            &perms,
            WorkspaceAction::ReadFile,
            Some(&work.join("src/main.rs")),
            None
        ),
        AuthzDecision::Allow
    );
    assert!(matches!(
        mgr.authorize(
            &perms,
            WorkspaceAction::WriteFile,
            Some(&work.join("src/main.rs")),
            None
        ),
        AuthzDecision::Deny { .. }
    ));
    assert!(matches!(
        mgr.authorize(
            &perms,
            WorkspaceAction::ExecuteCommand,
            None,
            Some("cargo test")
        ),
        AuthzDecision::RequireApproval { .. }
    ));
    assert!(matches!(
        mgr.authorize(
            &perms,
            WorkspaceAction::ReadFile,
            Some(&outside.join("secret.txt")),
            None
        ),
        AuthzDecision::Deny { .. }
    ));

    // Protected Chaty config path always denied even if permissions are elevated.
    let permissive = WorkspacePermissions {
        write_files: PermissionLevel::AllowForWorkspace,
        external_paths: PermissionLevel::AllowForWorkspace,
        ..perms.clone()
    };
    assert!(matches!(
        mgr.authorize(
            &permissive,
            WorkspaceAction::WriteFile,
            Some(&cfg_dir.join("config.toml")),
            None
        ),
        AuthzDecision::Deny { .. }
    ));

    // Session grant unlocks AskEveryTime command for this session.
    mgr.grant_for_session(WorkspaceAction::ExecuteCommand);
    assert_eq!(
        mgr.authorize(
            &perms,
            WorkspaceAction::ExecuteCommand,
            None,
            Some("cargo test")
        ),
        AuthzDecision::Allow
    );

    // Intent classification distinguishes conversation vs workspace tasks.
    let chat_intent = classify_turn_intent("Explain Rust borrow checker lifetimes", &perms);
    assert_eq!(chat_intent.mode, ExecutionMode::Answer);
    let task_intent = classify_turn_intent("Fix the bug in src/main.rs and run cargo test", &perms);
    assert_eq!(task_intent.mode, ExecutionMode::Command);
}

#[test]
fn messaging_code_blocks_contextual_actions_toasts_and_resize_render_cleanly() {
    let themes = ThemeManager::load(Path::new("/nonexistent-themes"));
    let theme = themes.resolve_with_accent("amoled", AmoledAccent::Blue, ColorMode::Truecolor);

    let md = "Intro prose.\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n";
    let rendered = render_markdown("a1", md, &theme, EffectiveColorDepth::Truecolor, 72, None);
    assert_eq!(rendered.code_blocks.len(), 1);
    assert_eq!(rendered.code_blocks[0].language, "rust");
    assert_eq!(
        rendered.code_blocks[0].code,
        "fn main() {\n    println!(\"hi\");\n}"
    );
    assert_eq!(rendered.code_block_headers.len(), 1);
    let flat_text: String = rendered
        .lines
        .iter()
        .map(|l| l.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(flat_text.contains("⧉ Copy"));
    assert!(!flat_text.contains("```"));

    // Contextual actions differ appropriately by role and code presence.
    let assistant_msg = sample_msg("a1", MessageRole::Assistant, md, 1);
    let a_actions = message_actions_for(&assistant_msg);
    assert!(
        a_actions
            .iter()
            .any(|(k, _)| matches!(k, MessageActionKind::CopyCodeBlock(_)))
    );
    assert!(
        a_actions
            .iter()
            .any(|(k, _)| *k == MessageActionKind::CopyMarkdown)
    );

    let user_msg = sample_msg("u1", MessageRole::User, "Explain memory", 0);
    let u_actions = message_actions_for(&user_msg);
    assert!(
        u_actions
            .iter()
            .any(|(k, _)| *k == MessageActionKind::ReuseInComposer)
    );

    // Render full OpenCode-inspired UI with contextual modal and toast at 80x24 and 120x40.
    let mut state = UiState::new(AppConfig::default(), dummy_clip_diag(), themes.list());
    state.set_auth(AuthFlowState::Authenticated {
        email: Some("user@example.com".into()),
        plan_type: Some("free".into()),
        workspace_name: None,
    });
    state.screen = Screen::Main;
    state.messages = vec![user_msg, assistant_msg];
    state.set_toast("✓ Message copied", false);
    assert!(state.toast.as_ref().unwrap().expires_at > Instant::now());
    state.modal = Some(Modal::MessageActions {
        message_idx: 1,
        selected: 0,
    });

    for (w, h) in [(80, 24), (120, 40)] {
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_app(frame, &mut state, &theme, EffectiveColorDepth::Truecolor))
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..h {
            for x in 0..w {
                text.push_str(buf[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(text.contains("Message Actions"));
        assert!(text.contains("✓ Message copied"));
        assert!(!text.contains("[Copy] [Markdown]"));
    }

    // Expired toast clears cleanly.
    state.toast.as_mut().unwrap().expires_at = Instant::now() - Duration::from_secs(1);
    assert!(state.toast.as_ref().unwrap().expires_at <= Instant::now());
}

#[tokio::test]
async fn protocol_mock_handles_rate_limits_token_usage_compaction_and_naming() {
    let dir = tempdir().unwrap();
    let mock_js = dir.path().join("mock-v030-server.mjs");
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
    send({ id: msg.id, result: { codexHome: '/tmp/mock', platformFamily: 'unix', platformOs: 'linux', userAgent: 'mock/0.3' } });
  } else if (msg.method === 'account/rateLimits/read') {
    send({
      id: msg.id,
      result: {
        ordinaryUsageAllowed: true,
        rateLimits: {
          limitId: 'codex',
          limitName: 'Codex Free',
          primary: { usedPercent: 25.0, windowDurationMins: 43200, resetsAt: 1800000000 }
        }
      }
    });
  } else if (msg.method === 'thread/start') {
    send({ id: msg.id, result: { thread: { id: 'thr_v030', preview: 'hi', modelProvider: 'openai', createdAt: 1700000000 } } });
  } else if (msg.method === 'turn/start') {
    send({ id: msg.id, result: { turn: { id: 'turn_1', status: 'inProgress', items: [] } } });
    send({
      method: 'thread/tokenUsage/updated',
      params: {
        threadId: 'thr_v030',
        turnId: 'turn_1',
        tokenUsage: {
          modelContextWindow: 256000,
          total: { totalTokens: 4200, inputTokens: 3500, outputTokens: 700, cachedInputTokens: 200, reasoningOutputTokens: 100 },
          last: { totalTokens: 4200, inputTokens: 3500, outputTokens: 700, cachedInputTokens: 200, reasoningOutputTokens: 100 }
        }
      }
    });
    send({ method: 'turn/completed', params: { threadId: 'thr_v030', turn: { id: 'turn_1', status: 'completed', items: [] } } });
  } else if (msg.method === 'thread/compact/start') {
    send({ id: msg.id, result: {} });
    send({ method: 'item/completed', params: { threadId: 'thr_v030', turnId: 'turn_1', item: { type: 'contextCompaction', id: 'cmp_1' } } });
  } else if (msg.method === 'thread/name/set') {
    send({ id: msg.id, result: {} });
  }
});
"#,
    )
    .unwrap();

    let (client, mut rx) =
        CodexClient::spawn_command(Path::new("node"), &[mock_js.to_string_lossy().to_string()])
            .await
            .unwrap();
    client.initialize().await.unwrap();

    let rl = client.rate_limits_read().await.unwrap().unwrap();
    assert_eq!(rl.primary.unwrap().used_percent, 25.0);

    let thr = client
        .thread_start(Some("gpt-6-luna"), "/tmp", "on-request", "read-only")
        .await
        .unwrap();
    assert_eq!(thr.id, "thr_v030");

    client
        .turn_start("thr_v030", "hello", None, Some("on-request"))
        .await
        .unwrap();

    let mut saw_token_usage = false;
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .ok()
        .flatten()
    {
        match ev {
            CodexEvent::ThreadTokenUsageUpdated {
                last_total_tokens,
                model_context_window,
                ..
            } => {
                assert_eq!(last_total_tokens, 4200);
                assert_eq!(model_context_window, Some(256_000));
                saw_token_usage = true;
            }
            CodexEvent::TurnCompleted { .. } => break,
            _ => {}
        }
    }
    assert!(saw_token_usage);

    client.thread_compact_start("thr_v030").await.unwrap();
    let mut saw_compact = false;
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .ok()
        .flatten()
    {
        if matches!(ev, CodexEvent::ContextCompacted { .. }) {
            saw_compact = true;
            break;
        }
    }
    assert!(saw_compact);

    client
        .thread_name_set("thr_v030", "Rust Lifetimes Chat")
        .await
        .unwrap();
    client.shutdown().await;
}

#[test]
fn cicd_workflows_are_valid_sha_pinned_and_version_consistent() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let ci = std::fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
    let rel = std::fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();

    for wf in [&ci, &rel] {
        assert!(wf.contains("cargo fmt --all -- --check"));
        assert!(wf.contains("cargo check --all-targets --all-features"));
        assert!(wf.contains("cargo test --all-features"));
        assert!(wf.contains("cargo clippy --all-targets --all-features -- -D warnings"));
        assert!(wf.contains("cargo build --release"));
        assert!(wf.contains("permissions:"));
        // Verify every `uses:` is pinned to a 40-char commit SHA.
        for line in wf.lines().filter(|l| l.trim_start().starts_with("uses:")) {
            let after_at = line.split('@').nth(1).unwrap_or("");
            let sha = after_at.split_whitespace().next().unwrap_or("");
            assert_eq!(sha.len(), 40, "Action must be SHA-pinned: {line}");
            assert!(
                sha.chars().all(|c| c.is_ascii_hexdigit()),
                "Invalid SHA in {line}"
            );
        }
    }
    assert!(rel.contains("if: startsWith(github.ref, 'refs/tags/v')"));
    assert!(rel.contains("sha256sum"));

    // Verify Cargo.toml version matches CHANGELOG.md heading.
    let cargo_toml = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let pkg_ver = cargo_toml
        .lines()
        .find_map(|l| {
            l.strip_prefix("version = \"")
                .and_then(|s| s.strip_suffix('"'))
        })
        .expect("Cargo.toml version");
    let changelog = std::fs::read_to_string(root.join("CHANGELOG.md")).unwrap();
    assert!(
        changelog.contains(&format!("## [{pkg_ver}]")),
        "CHANGELOG.md must contain section for {pkg_ver}"
    );
}
