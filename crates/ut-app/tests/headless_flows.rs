//! Headless UI flows for the v0.30 desktop workbench via `nsh_testing::Headless` (12 §5.1, §5.3).

use nsh_core::{Command, PasteEvent, PastedFile, desktop::DesktopCommand, platform::Os};
use nsh_engine::{EngineConfig, Environment, Points, Root, Size};
use nsh_testing::Headless;

fn start_desktop() -> Headless {
    let cfg = EngineConfig {
        viewport: Size::new(Points(1360.0), Points(840.0)),
        ..EngineConfig::new(Root::of::<ut_app::App>())
    };
    let mut app = Headless::start(cfg).expect("headless engine should start");
    app.wait_for("港口排班助手")
        .expect("initial workbench sidebar should render projects");
    app
}

#[test]
fn main_chat_renders_and_submits_message_via_fake_hub() -> Result<(), String> {
    let mut app = start_desktop();

    app.wait_for("text:/当前共 5 项等你/")?;
    assert!(!app.screen().enabled("id:composer-send")?);

    app.type_text("id:composer-input", "帮我复核今天的排班状态")?;
    assert!(app.screen().enabled("id:composer-send")?);
    app.submit("id:composer-input")?;

    app.wait_for("帮我复核今天的排班状态")?;
    app.wait_for("text:/已收到：「帮我复核今天的排班状态」/")?;
    assert_eq!(app.screen().input_text("id:composer-input")?, Some(""));
    Ok(())
}

#[test]
fn project_workbench_switches_four_tabs_and_triggers_patrol() -> Result<(), String> {
    let mut app = start_desktop();

    // Open project "港口排班助手" -> defaults to 线程 tab.
    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("修复夜班跨日排班冲突")?;

    // Switch to 状态 tab -> renders patrol markdown & sources, then trigger manual patrol.
    app.press("id:tab-status")?;
    app.wait_for("text:/班次冲突检测补齐边界单测/")?;
    app.wait_for("text:/排班助手项目群/")?;
    app.press("id:patrol-now-btn")?;
    app.wait_for("text:/最新巡检（手动触发）/")?;

    // Switch to 发件箱 tab -> shows project drafts.
    app.press("id:tab-outbox")?;
    app.wait_for("text:/以我名义 · 邮件 → 供应商联系人/")?;

    // Switch to 动作 tab -> shows actions from ut-project.yaml.
    app.press("id:tab-actions")?;
    app.wait_for("跑测试")?;
    app.wait_for("同步文档站")?;
    app.wait_for("生成催办")?;

    // Switch directly to second project -> updates threads and status reactively.
    app.press("id:project-proj-ops-handbook")?;
    app.wait_for("核对发布说明清单")?;
    app.press("id:tab-status")?;
    app.wait_for("text:/巡检索引已更新/")?;
    Ok(())
}

#[test]
fn project_one_click_actions_handle_direct_and_confirm_flows() -> Result<(), String> {
    let mut app = start_desktop();

    app.press("id:project-proj-harbor-roster")?;
    app.press("id:tab-actions")?;

    // Confirm-gated action (`sync-docs`) asks first, then runs and opens its action thread.
    app.press("id:action-run-sync-docs")?;
    app.wait_for("text:/confirm: true/")?;
    app.press("id:action-confirm-btn")?;
    app.wait_for("动作：同步文档站")?;
    app.wait_for("text:/已在目标节点执行一键动作「同步文档站」/")?;

    // Direct action (`test`) runs immediately without confirmation prompt.
    app.press("id:tab-actions")?;
    app.press("id:action-run-test")?;
    app.wait_for("动作：跑测试")?;
    Ok(())
}

#[test]
fn creating_project_thread_and_switching_preserves_per_lane_drafts() -> Result<(), String> {
    let mut app = start_desktop();

    app.type_text("id:composer-input", "主对话未发送草稿")?;
    app.press("id:project-proj-harbor-roster")?;
    assert_eq!(app.screen().input_text("id:composer-input")?, Some(""));

    // Create a brand new thread inside the project.
    app.press("id:new-thread-btn")?;
    app.wait_for("新线程 #3")?;
    app.type_text("id:composer-input", "新线程里的草稿")?;

    // Switch back to Main Chat -> restores its own draft cleanly.
    app.press("id:nav-main-chat")?;
    assert_eq!(
        app.screen().input_text("id:composer-input")?,
        Some("主对话未发送草稿")
    );
    Ok(())
}

#[test]
fn composer_ime_composing_and_screenshot_paste_work() -> Result<(), String> {
    let mut app = start_desktop();

    app.type_text("id:composer-input", "你好")?;
    app.compose("id:composer-input", "shijie")?;
    app.wait_for("IME 组合中")?;
    assert!(!app.screen().enabled("id:composer-send")?);

    app.compose("id:composer-input", "")?;
    let mut paste = PasteEvent::default();
    paste.files.push(PastedFile::new(
        "capture.png",
        "image/png",
        vec![0x89; 2048],
    ));
    app.paste("id:composer-input", &paste)?;
    app.wait_for("capture.png (2 KB)")?;
    assert!(app.screen().enabled("id:composer-send")?);

    app.press("id:composer-send")?;
    app.wait_for("你好")?;
    Ok(())
}

#[test]
fn desktop_tray_shows_live_waiting_count_from_fake_hub() -> Result<(), String> {
    let cfg = EngineConfig {
        viewport: Size::new(Points(1360.0), Points(840.0)),
        environment: Environment {
            os: Os::MacOs,
            ..Environment::default()
        },
        ..EngineConfig::new(Root::of::<ut_app::App>())
    };
    let mut app = Headless::start(cfg).expect("headless engine should start");
    app.wait_for("港口排班助手")?;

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
    assert!(tray.tooltip.contains("等你 5"), "tooltip: {}", tray.tooltip);
    assert!(
        tray.title.iter().any(|run| run.text.contains("等你 5")),
        "tray title runs: {:?}",
        tray.title
    );
    Ok(())
}
