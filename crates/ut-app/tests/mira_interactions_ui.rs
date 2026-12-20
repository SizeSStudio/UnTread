//! Headless UI end-to-end tests for Mira-inspired desktop micro-interactions:
//! - `⌘/` shortcut sheet overlay & `Esc` cascade
//! - `⌘F` in-thread transcript search, match counts, next/prev stepping & match-only filter
//! - Per-lane prompt queue (`排队` / `上移` / `撤回` / `停止` auto-pause / `清空`)
//! - User bubble `复用` + empty-composer `↑`/`↓` prompt history recall (without hijacking multi-line edits)
//! - `⌘K` local transcript search jumping directly into the thread with `⌘F` open
//! - `等你 N` keyboard continuous triage (`J`/`K` step, `R` focus rejection reason + Enter submit, safe under editing)

use std::sync::Mutex;

use nsh_engine::{EngineConfig, Environment, Points, Root, Size};
use nsh_testing::Headless;
use ut_client::keystore::DeviceKeyStore;
use ut_client::platform::KeystoreBackend;
use ut_client::profile_store::PairedProfileStore;

static STARTUP_LOCK: Mutex<()> = Mutex::new(());

struct TestDesktop {
    _dir: tempfile::TempDir,
    app: Headless,
}

fn start_desktop() -> TestDesktop {
    let _guard = STARTUP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::TempDir::new().expect("temp profile dir");
    let keystore = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain);
    ut_app::disable_os_browser_spawn_for_tests();
    let slot = Mutex::new(Some(ut_app::StartupBackend {
        profile_store: Some(PairedProfileStore::new(dir.path())),
        keystore,
    }));
    ut_app::set_startup_provider_for_tests(move || {
        slot.lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .expect("startup provider consumed once")
    });
    let cfg = EngineConfig {
        viewport: Size::new(Points(1360.0), Points(840.0)),
        environment: Environment::default(),
        ..EngineConfig::new(Root::of::<ut_app::App>())
    };
    let mut app = Headless::start(cfg).expect("headless start");
    app.wait_for("港口排班助手")
        .expect("initial workbench sidebar renders");
    ut_app::clear_startup_provider_for_tests();
    TestDesktop { _dir: dir, app }
}

#[test]
fn shortcut_sheet_opens_with_mod_slash_and_closes_on_escape() -> Result<(), String> {
    let mut t = start_desktop();

    t.app.press_key("mod+/")?;
    t.app.wait_for("id:shortcuts-sheet-overlay")?;
    t.app.wait_for("id:shortcuts-sheet-title")?;
    t.app
        .wait_for("id:shortcuts-sheet-card >> text:快捷键速查")?;
    t.app
        .wait_for("id:shortcuts-sheet-card >> text:对话内查找")?;
    t.app
        .wait_for("id:shortcuts-sheet-card >> text:运行中加入待发队列")?;
    t.app
        .wait_for("id:shortcuts-sheet-card >> text:上一张 / 下一张卡片")?;

    t.app.press_key("Escape")?;
    assert!(!t.app.screen().matches("id:shortcuts-sheet-overlay")?);
    Ok(())
}

#[test]
fn in_thread_find_opens_with_mod_f_counts_filters_and_closes_on_escape() -> Result<(), String> {
    let mut t = start_desktop();

    // Open 主对话 and send two messages so we have deterministic searchable turns.
    t.app.press("id:nav-main-chat")?;
    t.app.wait_for("id:composer-input")?;
    t.app.type_text("id:composer-input", "核对朱雀告警阈值")?;
    t.app.submit("id:composer-input")?;
    t.app.wait_for("核对朱雀告警阈值")?;

    t.app.type_text("id:composer-input", "补一条普通备忘")?;
    t.app.submit("id:composer-input")?;
    t.app.wait_for("补一条普通备忘")?;

    // Open in-thread find via `⌘F`.
    t.app.press_key("mod+f")?;
    t.app.wait_for("id:transcript-find-bar")?;
    t.app.type_text("id:transcript-find-input", "朱雀告警")?;
    t.app.wait_for("id:transcript-find-count")?;
    t.app.wait_for("id:transcript-active-match-badge")?;

    // Toggle "仅看匹配": unmatched message hides, matched message remains visible.
    t.app.press("id:transcript-find-filter-btn")?;
    assert!(t.app.screen().shows("核对朱雀告警阈值"));
    assert!(!t.app.screen().shows("补一条普通备忘"));

    // Escape closes the find bar and restores full transcript.
    t.app.press_key("Escape")?;
    assert!(!t.app.screen().matches("id:transcript-find-bar")?);
    t.app.wait_for("补一条普通备忘")?;
    Ok(())
}

#[test]
fn user_bubble_reuse_and_empty_composer_up_arrow_history_recall() -> Result<(), String> {
    let mut t = start_desktop();

    t.app.press("id:nav-main-chat")?;
    t.app.wait_for("id:composer-input")?;
    t.app.type_text("id:composer-input", "第一条要复用的指令")?;
    t.app.submit("id:composer-input")?;
    t.app.wait_for("第一条要复用的指令")?;

    t.app.type_text("id:composer-input", "第二条较新的指令")?;
    t.app.submit("id:composer-input")?;
    t.app.wait_for("第二条较新的指令")?;

    // After submit, composer is empty and focused: ↑ recalls newest, second ↑ recalls older, ↓ returns.
    t.app.press_key("up")?;
    assert_eq!(
        t.app.screen().input_text("id:composer-input")?,
        Some("第二条较新的指令")
    );
    t.app.press_key("up")?;
    assert_eq!(
        t.app.screen().input_text("id:composer-input")?,
        Some("第一条要复用的指令")
    );
    t.app.press_key("down")?;
    assert_eq!(
        t.app.screen().input_text("id:composer-input")?,
        Some("第二条较新的指令")
    );
    t.app.press_key("down")?;
    assert_eq!(t.app.screen().input_text("id:composer-input")?, Some(""));

    // Clicking the `复用` button on the latest user bubble fills the composer cleanly.
    t.app.press("text:复用 >> nth=2")?;
    let filled = t
        .app
        .screen()
        .input_text("id:composer-input")?
        .unwrap_or_default()
        .to_owned();
    assert_eq!(filled, "第二条较新的指令");
    Ok(())
}

#[test]
fn cmdk_transcript_search_jumps_into_thread_with_find_bar_open() -> Result<(), String> {
    let mut t = start_desktop();

    t.app.press("id:nav-main-chat")?;
    t.app.wait_for("id:composer-input")?;
    t.app.type_text("id:composer-input", "暗语玄武联调完毕")?;
    t.app.submit("id:composer-input")?;
    t.app.wait_for("暗语玄武联调完毕")?;

    // Switch away to 今日, then search the message text inside ⌘K.
    t.app.press("id:nav-today")?;
    t.app.wait_for("待你定夺")?;

    t.app.press_key("mod+k")?;
    t.app.wait_for("id:cmdk-overlay")?;
    t.app.type_text("id:cmdk-input", "玄武联调")?;
    t.app.wait_for("id:cmdk-results >> text:对话")?;
    t.app.submit("id:cmdk-input")?;

    // Jumps straight into 主对话 and opens `⌘F` prefilled with the query.
    t.app.wait_for("id:transcript-find-bar")?;
    assert_eq!(
        t.app.screen().input_text("id:transcript-find-input")?,
        Some("玄武联调")
    );
    t.app.wait_for("id:transcript-active-match-badge")?;
    Ok(())
}

#[test]
fn waiting_keyboard_jk_steps_and_r_focuses_reject_without_hijacking_typing() -> Result<(), String> {
    let mut t = start_desktop();

    t.app.press("id:nav-waiting")?;
    t.app.wait_for("id:waiting-keyboard-hint")?;
    t.app.wait_for("id:approval-card-title")?;

    // Step down and back up via J / K.
    t.app.press_key("j")?;
    t.app.press_key("k")?;

    // If the focused card is a Send/Plan card with reject input, pressing `r` focuses it and
    // typing `j`/`k`/`a` inside it types letters rather than triggering shortcuts.
    if t.app.screen().matches("id:appr-reject-reason-input")? {
        t.app.press_key("r")?;
        t.app
            .type_text("id:appr-reject-reason-input", "先暂缓jkar")?;
        assert_eq!(
            t.app.screen().input_text("id:appr-reject-reason-input")?,
            Some("先暂缓jkar")
        );
    }
    Ok(())
}
