//! Headless UI flows for S0 probe P1 via `nsh_testing::Headless` (12 §5.3, §8).

use std::time::{Duration, SystemTime};

use nsh_core::{Command, PasteEvent, PastedFile, desktop::DesktopCommand, platform::Os};
use nsh_engine::{Clock, EngineConfig, Environment, Points, Root, Size};
use nsh_testing::Headless;

fn start_desktop(manual_clock: bool) -> Headless {
    let mut cfg = EngineConfig {
        viewport: Size::new(Points(1280.0), Points(800.0)),
        ..EngineConfig::new(Root::of::<ut_app::App>())
    };
    if manual_clock {
        cfg.clock = Clock::manual(SystemTime::UNIX_EPOCH);
    }
    let mut app = Headless::start(cfg).expect("headless engine should start");
    app.wait_for("项目 Alpha · 桌面探针")
        .expect("initial workbench should render");
    app
}

#[test]
fn streaming_chinese_markdown_appends_and_heals_unclosed_fence() -> Result<(), String> {
    let mut app = start_desktop(true);

    app.press("id:demo-stream-btn")?;

    // Advance partway through the stream while the Rust code fence is still unclosed.
    app.fast_forward(Duration::from_millis(120))?;
    app.wait_for("text:/heal_tail/")?;

    // Advance to the end of the simulated stream and verify the completed table renders.
    app.fast_forward(Duration::from_secs(2))?;
    app.wait_for("text:/macOS 冷启/")?;
    app.wait_for("text:/空载内存 RSS/")?;
    app.wait_for("模拟流式回复")?;
    Ok(())
}

#[test]
fn switching_threads_and_projects_updates_messages_and_diff() -> Result<(), String> {
    let mut app = start_desktop(false);

    app.wait_for("crates/ut-client/src/markdown_stream.rs")?;

    // Switch to the second thread inside Project Alpha.
    app.press("id:thread-thread-ime")?;
    app.wait_for("crates/ut-app/src/ui/composer.rs")?;
    app.wait_for("text:/on_composition_change/")?;

    // Switch to Project Beta; active thread and DiffView should switch with it.
    app.press("id:project-proj-beta")?;
    app.wait_for("发件箱草稿预检样例")?;
    app.wait_for("crates/ut-client/src/workbench.rs")?;
    app.wait_for("text:/待确认外发草稿/")?;
    Ok(())
}

#[test]
fn submitting_multiline_input_appends_message_and_clears_draft() -> Result<(), String> {
    let mut app = start_desktop(false);

    assert!(!app.screen().enabled("id:composer-send")?);

    // Submit via Enter key on the multiline input.
    app.type_text("id:composer-input", "验证多行输入框回车提交")?;
    assert!(app.screen().enabled("id:composer-send")?);
    app.submit("id:composer-input")?;
    app.wait_for("验证多行输入框回车提交")?;
    assert_eq!(app.screen().input_text("id:composer-input")?, Some(""));

    // Submit a second message via the Send button.
    app.type_text("id:composer-input", "第二条按钮提交消息")?;
    app.press("id:composer-send")?;
    app.wait_for("第二条按钮提交消息")?;
    assert_eq!(app.screen().input_text("id:composer-input")?, Some(""));
    Ok(())
}

#[test]
fn diff_view_layout_toggle_switches_between_split_and_unified() -> Result<(), String> {
    let mut app = start_desktop(false);

    app.wait_for("Split")?;
    app.press("id:toggle-diff-btn")?;
    app.wait_for("Unified")?;
    app.press("id:toggle-diff-btn")?;
    app.wait_for("Split")?;
    Ok(())
}

#[test]
fn pasting_screenshot_attaches_chip_and_submits_with_message() -> Result<(), String> {
    let mut app = start_desktop(false);

    let mut paste = PasteEvent::default();
    paste.files.push(PastedFile::new(
        "screenshot.png",
        "image/png",
        vec![0x89; 2048],
    ));
    app.paste("id:composer-input", &paste)?;
    app.wait_for("screenshot.png (2 KB)")?;
    assert!(app.screen().enabled("id:composer-send")?);

    app.press("id:composer-send")?;
    app.wait_for("（已附 1 个截图/文件）")?;
    Ok(())
}

#[test]
fn ime_composition_disables_submit_until_committed() -> Result<(), String> {
    let mut app = start_desktop(false);

    app.type_text("id:composer-input", "你好")?;
    assert!(app.screen().enabled("id:composer-send")?);

    // Entering CJK IME composition disables Send and displays the composing indicator.
    app.compose("id:composer-input", "shijie")?;
    app.wait_for("IME 组合中")?;
    assert!(!app.screen().enabled("id:composer-send")?);

    // Committing composition restores submission cleanly without losing draft text.
    app.compose("id:composer-input", "")?;
    app.type_text("id:composer-input", "世界")?;
    assert!(app.screen().enabled("id:composer-send")?);
    app.submit("id:composer-input")?;
    app.wait_for("你好世界")?;
    Ok(())
}

#[test]
fn desktop_tray_registers_waiting_badge_and_icon_on_macos() -> Result<(), String> {
    let cfg = EngineConfig {
        viewport: Size::new(Points(1280.0), Points(800.0)),
        environment: Environment {
            os: Os::MacOs,
            ..Environment::default()
        },
        ..EngineConfig::new(Root::of::<ut_app::App>())
    };
    let mut app = Headless::start(cfg).expect("headless engine should start");
    app.wait_for("项目 Alpha · 桌面探针")?;

    let tray_cmd = app.screen().commands().iter().rev().find_map(|(_, cmd)| {
        if let Command::Desktop(desktop_cmd) = cmd
            && let DesktopCommand::SetTray(Some(tray)) = desktop_cmd.as_ref()
        {
            Some(tray.clone())
        } else {
            None
        }
    });
    let tray = tray_cmd.expect("expected DesktopCommand::SetTray on macOS");
    assert!(tray.tooltip.contains("等你 3"), "tooltip: {}", tray.tooltip);
    assert!(
        tray.title.iter().any(|run| run.text.contains("等你 3")),
        "tray title runs: {:?}",
        tray.title
    );
    assert!(tray.icon.is_some(), "tray icon should be inline SVG");
    assert!(!tray.menu.is_empty(), "tray menu should have items");
    Ok(())
}
