//! Headless UI flows for the v0.30 desktop workbench via `nsh_testing::Headless` (12 §5.1, §5.3).

use nsh_core::{Command, PasteEvent, PastedFile, desktop::DesktopCommand, platform::Os};
use nsh_engine::{EngineConfig, Environment, Points, Root, Size};
use nsh_testing::Headless;

fn start_desktop() -> Headless {
    ut_app::disable_os_browser_spawn_for_tests();
    let cfg = EngineConfig {
        viewport: Size::new(Points(1360.0), Points(840.0)),
        ..EngineConfig::new(Root::of::<ut_app::App>())
    };
    let mut app = Headless::start(cfg).expect("headless engine should start");
    app.wait_for("港口排班助手")
        .expect("initial workbench sidebar should render projects");
    app
}

fn start_desktop_with_demo_controls() -> Headless {
    ut_app::disable_os_browser_spawn_for_tests();
    let cfg = EngineConfig {
        viewport: Size::new(Points(1360.0), Points(840.0)),
        ..EngineConfig::new(Root::of::<ut_app::DemoControlsApp>())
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

#[test]
fn thread_tool_call_expands_and_opens_diff_inspector_with_split_unified_toggle()
-> Result<(), String> {
    let mut app = start_desktop();

    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("text:/编辑 src\\/scheduler\\/overnight.rs/")?;

    // Expand tool call details and open Diff in the right inspector panel.
    app.press("id:tool-toggle-it_sched_2")?;
    app.wait_for("text:/补齐跨日时间折算与重叠计算/")?;
    app.press("id:tool-open-diff-it_sched_2")?;

    app.wait_for("变更 Diff")?;
    app.wait_for("Split")?;
    app.press("id:toggle-diff-mode-btn")?;
    app.wait_for("Unified")?;
    app.press("id:toggle-diff-panel-btn")?;
    Ok(())
}

#[test]
fn parallel_multi_thread_tabs_switch_and_close_cleanly() -> Result<(), String> {
    let mut app = start_desktop();

    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("修复夜班跨日排班冲突")?;

    // Write a draft in thread 1, then open thread 2 into the parallel multi-thread strip.
    app.type_text("id:composer-input", "线程一草稿")?;
    app.press("id:thread-th_harbor_api")?;
    app.wait_for("text:/供应商字段 v2 兼容适配草稿/")?;
    assert_eq!(app.screen().input_text("id:composer-input")?, Some(""));

    // Switch back and forth via the top parallel multi-thread tabs -> draft is preserved.
    app.press("id:open-tab-th_harbor_sched")?;
    assert_eq!(
        app.screen().input_text("id:composer-input")?,
        Some("线程一草稿")
    );
    app.press("id:open-tab-th_harbor_api")?;
    app.wait_for("text:/供应商字段 v2 兼容适配草稿/")?;
    app.press("id:close-tab-th_harbor_api")?;
    Ok(())
}

#[test]
fn thread_agent_switcher_progress_drawer_and_stop_resume_work() -> Result<(), String> {
    let mut app = start_desktop();

    app.press("id:project-proj-harbor-roster")?;
    app.press("id:toggle-progress-btn")?;
    app.wait_for("text:/修复跨日夜班重叠漏判并补齐测试/")?;

    // Switch per-thread agent to Claude and back to default.
    app.press("id:agent-opt-claude")?;
    app.wait_for("text:/claude-agent-acp/")?;
    app.press("id:agent-opt-default")?;
    app.wait_for("text:/已恢复角色默认 agent/")?;

    // Resume then Stop run on this thread.
    app.press("id:run-toggle-btn")?;
    app.wait_for("停止")?;
    app.press("id:run-toggle-btn")?;
    app.wait_for("继续")?;
    Ok(())
}

#[test]
fn thread_live_delta_stream_and_html_browser_open_without_embedding() -> Result<(), String> {
    // Default App hides demo simulation buttons and displays full HTML target path on the button.
    let mut normal = start_desktop();
    normal.press("id:project-proj-harbor-roster")?;
    assert!(normal.screen().enabled("id:stream-sim-btn").is_err());
    normal.wait_for(
        "text:/用浏览器打开 \\/workspace\\/harbor-roster\\/reports\\/shift-audit\\.html/",
    )?;
    normal.press("id:open-html-btn-0")?;
    // N10: nonexistent local HTML path is safely refused instead of invoking the OS opener.
    normal.wait_for("text:/本地 HTML 文件不存在：.*shift-audit.html/")?;

    // With explicit demo controls switch enabled, live Delta/Snapshot probe heals Markdown fences.
    let mut demo = start_desktop_with_demo_controls();
    demo.press("id:project-proj-harbor-roster")?;
    demo.press("id:stream-sim-btn")?;
    demo.wait_for("text:/macOS 冷启/")?;
    demo.wait_for("text:/heal_tail/")?;
    Ok(())
}
