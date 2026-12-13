use chaty::config::{AmoledAccent, AppConfig, ColorMode};
use chaty::domain::{Conversation, ConversationSource, Message, MessageRole};
use chaty::markdown::{extract_code_blocks, markdown_to_plain_text, render_markdown};
use chaty::storage::Storage;
use chaty::theme::{BUILTIN_THEMES, EffectiveColorDepth, ThemeManager};
use chaty::ui::anim::AnimationState;
use chaty::ui::composer::Composer;
use ratatui::style::Color;
use tempfile::tempdir;

#[test]
fn config_roundtrip_and_defaults() {
    let dir = tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mut cfg = AppConfig::load_or_default(&cfg_path).unwrap();
    assert_eq!(cfg.theme, "amoled");
    assert_eq!(cfg.appearance.amoled_accent, AmoledAccent::Blue);
    assert!(cfg.appearance.mouse_enabled);
    assert_eq!(cfg.security.approval_policy, "untrusted");
    assert_eq!(cfg.security.sandbox_mode, "read-only");

    cfg.theme = "kali-blue".into();
    cfg.selected_model = Some("gpt-5".into());
    cfg.appearance.amoled_accent = AmoledAccent::Orange;
    cfg.save(&cfg_path).unwrap();

    let reloaded = AppConfig::load_or_default(&cfg_path).unwrap();
    assert_eq!(reloaded.theme, "kali-blue");
    assert_eq!(reloaded.selected_model.as_deref(), Some("gpt-5"));
    assert_eq!(reloaded.appearance.amoled_accent, AmoledAccent::Orange);
}

#[test]
fn themes_load_all_builtins_amoled_accents_and_degrade_cleanly() {
    let dir = tempdir().unwrap();
    ThemeManager::seed_missing_builtins(dir.path()).unwrap();

    // User custom theme is preserved across seeding and accent changes
    let user_theme = dir.path().join("amoled.toml");
    let custom_raw = std::fs::read_to_string(&user_theme)
        .unwrap()
        .replace("Chaty AMOLED", "My AMOLED");
    std::fs::write(&user_theme, custom_raw).unwrap();
    ThemeManager::seed_missing_builtins(dir.path()).unwrap();
    assert!(
        std::fs::read_to_string(&user_theme)
            .unwrap()
            .contains("My AMOLED")
    );

    let mgr = ThemeManager::load(dir.path());
    assert!(mgr.list().len() >= BUILTIN_THEMES.len());
    for (id, _) in BUILTIN_THEMES {
        let t = mgr.resolve(id, ColorMode::Truecolor);
        assert!(!t.name.is_empty());
    }

    // All 4 AMOLED accent variants keep #000000 background & subtle borders while varying primary
    let mut primaries = Vec::new();
    for accent in AmoledAccent::ALL {
        let t = mgr.resolve_with_accent("amoled", *accent, ColorMode::Truecolor);
        assert_eq!(t.background, Color::Rgb(0, 0, 0));
        assert_eq!(t.surface, Color::Rgb(5, 7, 11));
        assert_eq!(t.border, Color::Rgb(32, 42, 56));
        assert_eq!(t.border_subtle, Color::Rgb(17, 24, 32));
        primaries.push(t.primary);
    }
    primaries.dedup();
    assert_eq!(primaries.len(), 4);

    // High Contrast should not use bright pure white borders
    let hc = mgr.resolve("high-contrast", ColorMode::Truecolor);
    assert_ne!(hc.border, Color::Rgb(255, 255, 255));

    let no_color = mgr.resolve_with_accent("amoled", AmoledAccent::Pink, ColorMode::NoColor);
    assert_eq!(no_color.primary, Color::Reset);
    assert_eq!(no_color.background, Color::Reset);

    let ansi256 = mgr.resolve("dracula", ColorMode::Ansi256);
    assert!(matches!(ansi256.primary, Color::Indexed(_)));
}

#[test]
fn animation_state_ticks_when_active_and_stops_on_completion_or_reduced_motion() {
    let mut anim = AnimationState {
        reduced_motion: false,
        ..Default::default()
    };
    assert!(!anim.is_animating());
    assert!(!anim.tick());

    anim.ops.generating_response = true;
    assert!(anim.is_animating());
    let f0 = anim.braille();
    assert!(anim.tick());
    let f1 = anim.braille();
    assert_ne!(f0, f1);

    // Completion stops animation
    anim.ops.generating_response = false;
    assert!(!anim.is_animating());
    assert!(!anim.tick());

    // Error / clear_all stops all active operations
    anim.ops.authenticating = true;
    anim.ops.loading_models = true;
    anim.ops.mcp_connecting = true;
    assert!(anim.is_animating());
    anim.ops.clear_all();
    assert!(!anim.is_animating());

    // Reduced motion returns static fallback and does not animate
    anim.reduced_motion = true;
    anim.ops.authenticating = true;
    assert_eq!(anim.braille(), "◌");
    assert!(!anim.tick());
}

#[test]
fn markdown_plain_text_and_code_blocks_preserve_indentation_and_unicode() {
    let md = "# مرحبا\n\nHere is **Rust** code:\n\n```rust\nfn main() {\n    println!(\"السلام عليكم\");\n}\n```\n\n- item 1\n- item 2";
    let plain = markdown_to_plain_text(md);
    assert!(plain.contains("مرحبا"));
    assert!(plain.contains("Here is Rust code:"));
    assert!(plain.contains("println!(\"السلام عليكم\");"));

    let blocks = extract_code_blocks("m1", md);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].language, "rust");
    assert_eq!(
        blocks[0].code,
        "fn main() {\n    println!(\"السلام عليكم\");\n}"
    );

    let dir = tempdir().unwrap();
    let mgr = ThemeManager::load(dir.path());
    let theme = mgr.resolve("amoled", ColorMode::Truecolor);
    let rendered = render_markdown(
        "m1",
        md,
        &theme,
        EffectiveColorDepth::Truecolor,
        80,
        Some(0),
    );
    assert!(!rendered.lines.is_empty());
    assert_eq!(rendered.code_blocks.len(), 1);
}

#[test]
fn composer_multiline_cursor_and_history() {
    let mut c = Composer::new();
    c.insert_str("hello");
    c.insert_newline();
    c.insert_str("world");
    assert_eq!(c.text(), "hello\nworld");

    c.move_up();
    c.move_end();
    c.insert_char('!');
    assert_eq!(c.text(), "hello!\nworld");

    let sent = c.submit().unwrap();
    assert_eq!(sent, "hello!\nworld");
    assert!(c.is_empty());

    c.move_up();
    assert_eq!(c.text(), "hello!\nworld");
}

#[test]
fn sqlite_storage_fts_bookmarks_and_backup() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("chaty.db");
    let mut storage = Storage::open(&db_path).unwrap();

    let conv = Conversation {
        id: "thread-1".into(),
        source: ConversationSource::Native,
        title: "Linux Memory Guide".into(),
        title_manual: false,
        auto_named: false,
        model: Some("gpt-5".into()),
        provider: Some("openai".into()),
        archived: false,
        bookmarked: false,
        continued_from_id: None,
        import_batch_id: None,
        created_at: 1000,
        updated_at: 2000,
        metadata_json: None,
    };
    storage.upsert_conversation(&conv).unwrap();

    let msg = Message {
        id: "msg-1".into(),
        conversation_id: "thread-1".into(),
        seq: 0,
        role: MessageRole::Assistant,
        content: "Virtual memory uses page tables and swap.".into(),
        raw_markdown: "Virtual memory uses page tables and swap.".into(),
        model: Some("gpt-5".into()),
        tool_name: None,
        tool_server: None,
        tool_status: None,
        mcp_app_uri: None,
        created_at: 1001,
    };
    storage.upsert_message(&msg, &conv.title).unwrap();

    assert!(storage.toggle_bookmark("thread-1").unwrap());
    let hits = storage.search("page tables", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].conversation_id, "thread-1");

    let backup_path = dir.path().join("backup.db");
    storage.backup_to(&backup_path).unwrap();
    assert!(backup_path.exists());
}
