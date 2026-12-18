//! Headless flows for the S3 cross-project board, the embedded PTY terminal drawer (`⌘J`), and
//! the Browser MCP status group in Settings → 技能与 MCP.

use std::ops::{Deref, DerefMut};
use std::sync::Mutex;
use std::time::Duration;

use nsh_core::platform::Os;
use nsh_engine::{EngineConfig, Environment, Points, Root, Size};
use nsh_testing::Headless;
use ut_client::keystore::DeviceKeyStore;
use ut_client::platform::KeystoreBackend;
use ut_client::profile_store::PairedProfileStore;

static STARTUP_LOCK: Mutex<()> = Mutex::new(());

struct TestApp {
    _dir: tempfile::TempDir,
    app: Headless,
}

impl Deref for TestApp {
    type Target = Headless;

    fn deref(&self) -> &Self::Target {
        &self.app
    }
}

impl DerefMut for TestApp {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.app
    }
}

fn start_desktop() -> TestApp {
    let _guard = STARTUP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ut_app::disable_os_browser_spawn_for_tests();
    let dir = tempfile::TempDir::new().expect("temp profile dir");
    let slot = Mutex::new(Some(ut_app::StartupBackend {
        profile_store: Some(PairedProfileStore::new(dir.path())),
        keystore: DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain),
    }));
    ut_app::set_startup_provider_for_tests(move || {
        slot.lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .expect("test startup provider must be consumed once per Headless::start")
    });
    let mut app = Headless::start(EngineConfig {
        viewport: Size::new(Points(1440.0), Points(900.0)),
        environment: Environment {
            os: Os::default(),
            ..Environment::default()
        },
        ..EngineConfig::new(Root::of::<ut_app::App>())
    })
    .expect("headless engine should start");
    app.wait_for("港口排班助手")
        .expect("first screen should render");
    ut_app::clear_startup_provider_for_tests();
    TestApp { _dir: dir, app }
}

/// Demo threads (fake hub): one pending verdict, one settled thread.
const HARBOR_THREAD: &str = "对接供应商字段变更";
const HANDBOOK_THREAD: &str = "核对发布说明清单";

#[test]
fn board_view_renders_five_columns_filters_and_navigates_to_card_target() -> Result<(), String> {
    let mut app = start_desktop();
    assert!(!app.screen().matches("id:nav-board")?);
    let filter = "id:sidebar-filter-input";
    let before = app.screen().layout(filter)?.ok_or(filter)?.bounds;
    app.press("id:nav-more")?;
    app.wait_for("id:nav-board")?;
    assert_eq!(app.screen().layout(filter)?.ok_or(filter)?.bounds, before);
    app.press("id:nav-board")?;
    app.wait_for("id:board-view")?;
    app.wait_for("id:board-title >> text:跨项目看板")?;
    app.wait_for("id:board-summary >> text:/^共 \\d+ 条 · 进行中 \\d+ · 待定夺 \\d+$/")?;
    app.wait_for_gone("id:nav-board", Duration::from_secs(2))?;
    assert!(app.screen().selected("id:nav-more")?);
    app.wait_for("id:nav-more >> text:看板")?;
    app.press("id:nav-more")?;
    assert!(app.screen().selected("id:nav-board")?);
    app.press_key("Escape")?;
    app.wait_for_gone("id:nav-board", Duration::from_secs(2))?;
    app.wait_for("id:board-view")?;

    for (id, label) in [
        ("board-col-decide", "待定夺"),
        ("board-col-running", "进行中"),
        ("board-col-waiting", "等待中"),
        ("board-col-review", "待复核"),
        ("board-col-done", "近期完成"),
    ] {
        app.wait_for(&format!("id:{id} >> text:{label}"))?;
        app.wait_for(&format!("id:{id}-count >> text:/^\\d+$/"))?;
    }
    // Demo threads from two projects show up as cards with their project pill; the outbox
    // drafts land in 待定夺.
    app.wait_for("id:board-col-decide >> text:/^外发草稿 → /")?;
    app.wait_for(&format!("id:board-col-review >> text:{HARBOR_THREAD}"))?;
    assert!(!app.screen().matches(&format!("id:board-col-done >> text:{HARBOR_THREAD}"))?);
    app.wait_for(&format!("id:board-col-done >> text:{HANDBOOK_THREAD}"))?;
    app.wait_for(&format!("id:board-columns >> text:{HARBOR_THREAD}"))?;
    app.wait_for(&format!("id:board-columns >> text:{HANDBOOK_THREAD}"))?;
    app.wait_for("id:board-columns >> text:巡检文档库")?;

    // Keyword filter narrows every column; `清空筛选` appears only while filtering.
    assert!(!app.screen().matches("id:board-clear-filters")?);
    app.type_text("id:board-search-input", "供应商")?;
    app.wait_for("id:board-clear-filters")?;
    app.wait_for(&format!("id:board-columns >> text:{HARBOR_THREAD}"))?;
    app.wait_for_gone(
        &format!("id:board-columns >> text:{HANDBOOK_THREAD}"),
        Duration::from_secs(5),
    )?;
    app.press("id:board-clear-filters")?;
    app.wait_for(&format!("id:board-columns >> text:{HANDBOOK_THREAD}"))?;
    assert!(!app.screen().matches("id:board-clear-filters")?);

    // A keyword nothing matches leaves calm empty columns.
    app.type_text("id:board-search-input", "zzzz-nothing")?;
    for id in [
        "board-col-decide",
        "board-col-running",
        "board-col-waiting",
        "board-col-review",
        "board-col-done",
    ] {
        app.wait_for(&format!("id:{id}-empty >> text:暂无条目"))?;
    }
    app.press("id:board-clear-filters")?;

    // Project filter keeps only that project's cards.
    app.press("id:board-project-filter")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[巡检文档库]")?;
    app.wait_for("id:board-project-filter >> text:巡检文档库")?;
    app.wait_for("id:board-clear-filters")?;
    app.wait_for(&format!("id:board-columns >> text:{HANDBOOK_THREAD}"))?;
    app.wait_for_gone(
        &format!("id:board-columns >> text:{HARBOR_THREAD}"),
        Duration::from_secs(5),
    )?;
    assert!(
        !app.screen()
            .matches("id:board-col-decide >> text:/^外发草稿 → /")?
    );
    app.press("id:board-clear-filters")?;
    app.wait_for("id:board-project-filter >> text:全部项目")?;
    app.wait_for(&format!("id:board-columns >> text:{HARBOR_THREAD}"))?;

    // Clicking a thread card opens that thread.
    app.press(&format!("id:board-columns >> text:{HANDBOOK_THREAD}"))?;
    app.wait_for("id:thread-workbench")?;
    app.wait_for("id:thread-crumb-title")?;
    app.wait_for(&format!("id:thread-workbench >> text:{HANDBOOK_THREAD}"))?;
    assert!(!app.screen().matches("id:board-view")?);
    Ok(())
}

#[test]
fn board_opens_exact_ask_and_verdict_without_losing_the_board() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:nav-more")?;
    app.press("id:nav-board")?;
    app.wait_for("id:board-card-waiting-approval-ap_ask_shift")?;
    app.press("id:board-card-waiting-approval-ap_ask_shift")?;
    app.wait_for("id:right-inspector >> id:appr-reply-input")?;
    app.press("id:inspector-close-btn")?;
    app.wait_for("id:board-card-review-rev_fallback_1")?;
    app.press("id:board-card-review-rev_fallback_1")?;
    app.wait_for("id:right-inspector >> id:review-findings-text")?;
    app.wait_for("id:board-view")?;
    Ok(())
}

#[cfg(not(windows))]
#[test]
fn terminal_drawer_toggles_runs_real_pty_command_and_closes() -> Result<(), String> {
    let mut app = start_desktop();
    assert!(!app.screen().matches("id:terminal-drawer")?);

    // `⌘J` opens and `Esc` closes the drawer.
    app.press_key("mod+j")?;
    app.wait_for("id:terminal-drawer")?;
    app.press_key("Escape")?;
    app.wait_for_gone("id:terminal-drawer", Duration::from_secs(5))?;

    // The sidebar button opens it with a live login shell.
    app.press("id:nav-terminal")?;
    app.wait_for("id:terminal-drawer")?;
    assert!(app.screen().selected("id:nav-terminal")?);
    app.wait_for("id:terminal-header >> text:内置终端")?;
    app.wait_for_within("id:terminal-status >> text:运行中", Duration::from_secs(20))?;
    app.wait_for("id:terminal-cwd")?;
    app.wait_for("id:terminal-input")?;

    // Height toggle switches between the two presets.
    app.wait_for("id:terminal-height-toggle >> text:加高")?;
    app.press("id:terminal-height-toggle")?;
    app.wait_for("id:terminal-height-toggle >> text:标准")?;
    app.press("id:terminal-height-toggle")?;
    app.wait_for("id:terminal-height-toggle >> text:加高")?;

    // A real command runs in the PTY: `printf` assembles the marker so only real output (not the
    // echoed command line) reads exactly `UT_S3_PTY_OK`.
    app.type_text("id:terminal-input", "printf 'UT_S3_%s\\n' PTY_OK")?;
    app.submit("id:terminal-input")?;
    app.wait_for_within(
        "id:terminal-screen >> text:UT_S3_PTY_OK",
        Duration::from_secs(20),
    )?;
    // Submitting clears the input back to its placeholder.
    app.wait_for("id:terminal-drawer >> text:输入命令后按 Enter 执行…")?;

    // `执行` button sends too.
    app.type_text("id:terminal-input", "printf 'UT_S3_%s\\n' BTN_OK")?;
    app.press("id:terminal-send-btn")?;
    app.wait_for_within(
        "id:terminal-screen >> text:UT_S3_BTN_OK",
        Duration::from_secs(20),
    )?;

    // `清屏` wipes the screen (the shell redraws only its prompt).
    app.press("id:terminal-clear")?;
    app.wait_for_gone(
        "id:terminal-screen >> text:UT_S3_PTY_OK",
        Duration::from_secs(20),
    )?;

    // `Ctrl+C` interrupts a running command and the shell stays usable. Wait for the pre-sleep
    // marker so SIGINT always lands on the foreground `sleep 30` job rather than racing ZLE/bash.
    app.type_text(
        "id:terminal-input",
        "printf 'UT_S3_%s\\n' SLEEPING && sleep 30",
    )?;
    app.submit("id:terminal-input")?;
    app.wait_for_within(
        "id:terminal-screen >> text:UT_S3_SLEEPING",
        Duration::from_secs(20),
    )?;
    app.press("id:terminal-ctrl-c")?;
    app.type_text("id:terminal-input", "printf 'UT_S3_%s\\n' AFTER_INT")?;
    app.submit("id:terminal-input")?;
    app.wait_for_within(
        "id:terminal-screen >> text:UT_S3_AFTER_INT",
        Duration::from_secs(20),
    )?;

    // `重启` starts a fresh shell with an empty screen.
    app.press("id:terminal-restart")?;
    app.wait_for_gone(
        "id:terminal-screen >> text:UT_S3_AFTER_INT",
        Duration::from_secs(20),
    )?;
    app.wait_for_within("id:terminal-status >> text:运行中", Duration::from_secs(20))?;

    // A hidden shell keeps its state and the input the user has not submitted.
    app.type_text("id:terminal-input", "UT_TEST_MARK=KEPT")?;
    app.submit("id:terminal-input")?;
    app.type_text("id:terminal-input", "printf 'UT_S3_%s\\n' $UT_TEST_MARK")?;
    app.press("id:terminal-close-btn")?;
    app.wait_for_gone("id:terminal-drawer", Duration::from_secs(5))?;
    assert!(!app.screen().selected("id:nav-terminal")?);

    // A new shell would have lost both the variable and the draft.
    app.press_key("mod+j")?;
    app.wait_for("id:terminal-drawer")?;
    app.submit("id:terminal-input")?;
    app.wait_for_within(
        "id:terminal-screen >> text:UT_S3_KEPT",
        Duration::from_secs(20),
    )?;
    app.press_key("mod+j")?;
    app.wait_for_gone("id:terminal-drawer", Duration::from_secs(5))?;
    Ok(())
}

#[test]
fn settings_skills_displays_browser_mcp_status_and_refresh() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:nav-settings")?;
    app.wait_for("id:settings-view")?;
    app.press("id:settings-nav-skills")?;
    app.wait_for("id:settings-title >> text:技能与 MCP")?;

    app.wait_for("id:settings-browser-mcp-group")?;
    app.wait_for("text:浏览器协作（Browser MCP）")?;
    // The demo hub has a local CLI but no browser server in any agent profile.
    app.wait_for("id:settings-browser-mcp-state >> text:未接入代理")?;
    app.wait_for(
        "id:settings-browser-mcp-status >> text:代理配置未接入浏览器 MCP；节点端主动注入默认关闭",
    )?;
    app.wait_for("id:settings-browser-mcp-tools >> text:1 个可用")?;
    app.wait_for("id:settings-browser-mcp-tool-ego-browser >> text:ego-browser")?;
    app.wait_for("id:settings-browser-mcp-tool-playwright-mcp >> text:未安装")?;
    assert!(!app.screen().matches("id:settings-browser-mcp-empty")?);
    app.wait_for(
        "id:settings-browser-mcp-policy >> text:节点端浏览器主动注入默认关闭，仅在你显式开启后生效，且只读巡检、群聊和非你本人的会话会自动拒绝；代理配置里手动启用的服务请自行控制作用范围。",
    )?;
    app.wait_for("id:settings-browser-mcp-policy >> text:/--browser-mcp-cmd/")?;

    app.wait_for("id:settings-browser-mcp-refresh >> text:刷新检测")?;
    assert!(app.screen().enabled("id:settings-browser-mcp-refresh")?);
    app.press("id:settings-browser-mcp-refresh")?;
    app.wait_for("id:settings-browser-mcp-refresh >> text:刷新检测")?;
    app.wait_for("id:settings-browser-mcp-state >> text:未接入代理")?;

    // Settings search finds the group by its browser words (including its own title).
    for q in ["浏览器", "浏览器协作", "browser", "browser mcp"] {
        app.clear("id:settings-search-input")?;
        app.type_text("id:settings-search-input", q)?;
        app.wait_for_gone("id:settings-nav-appearance", Duration::from_secs(5))?;
        app.wait_for("id:settings-nav-skills")?;
    }
    Ok(())
}
