//! Headless UI flows for the v0.30 Direction A v8 desktop workbench via `nsh_testing::Headless`
//! (12 §5.1, §5.3, D26).

use std::ops::{Deref, DerefMut};
use std::sync::Mutex;

use nsh_core::{
    Command, PasteEvent, PastedFile,
    desktop::{DesktopCommand, WindowRequest},
    platform::Os,
};
use nsh_engine::{EngineConfig, Environment, Points, Root, Size};
use nsh_testing::Headless;
use ut_client::keystore::{DeviceKeyStore, KeystoreError};
use ut_client::platform::KeystoreBackend;
use ut_client::profile_store::PairedProfileStore;

static STARTUP_LOCK: Mutex<()> = Mutex::new(());

struct TestDesktop {
    _dir: tempfile::TempDir,
    app: Headless,
}

impl Deref for TestDesktop {
    type Target = Headless;

    fn deref(&self) -> &Self::Target {
        &self.app
    }
}

impl DerefMut for TestDesktop {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.app
    }
}

fn start_desktop_with_backend(
    root: Root,
    environment: Environment,
    dir: tempfile::TempDir,
    keystore: Result<DeviceKeyStore, KeystoreError>,
) -> TestDesktop {
    let _guard = STARTUP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ut_app::disable_os_browser_spawn_for_tests();
    let slot = Mutex::new(Some(ut_app::StartupBackend {
        profile_store: Some(PairedProfileStore::new(dir.path())),
        keystore,
    }));
    ut_app::set_startup_provider_for_tests(move || {
        slot.lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .expect("test startup provider must be consumed once per Headless::start")
    });
    let cfg = EngineConfig {
        viewport: Size::new(Points(1360.0), Points(840.0)),
        environment,
        ..EngineConfig::new(root)
    };
    let mut app = Headless::start(cfg).expect("headless engine should start");
    app.wait_for("港口排班助手")
        .expect("initial workbench sidebar should render projects");
    ut_app::clear_startup_provider_for_tests();
    TestDesktop { _dir: dir, app }
}

fn start_desktop() -> TestDesktop {
    let dir = tempfile::TempDir::new().expect("temp profile dir");
    let keystore = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain);
    start_desktop_with_backend(
        Root::of::<ut_app::App>(),
        Environment::default(),
        dir,
        keystore,
    )
}

fn start_desktop_on_os(os: Os) -> TestDesktop {
    let dir = tempfile::TempDir::new().expect("temp profile dir");
    let keystore = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain);
    start_desktop_with_backend(
        Root::of::<ut_app::App>(),
        Environment {
            os,
            ..Environment::default()
        },
        dir,
        keystore,
    )
}

fn start_desktop_with_demo_controls() -> TestDesktop {
    let dir = tempfile::TempDir::new().expect("temp profile dir");
    let keystore = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain);
    start_desktop_with_backend(
        Root::of::<ut_app::DemoControlsApp>(),
        Environment::default(),
        dir,
        keystore,
    )
}

/// Opens a project thread the way a user jumps to one: `⌘K`, search, pick the thread.
fn open_thread(app: &mut TestDesktop, lane: &str, query: &str) -> Result<(), String> {
    app.press("id:open-cmdk-btn")?;
    app.wait_for("id:cmdk-overlay")?;
    app.type_text("id:cmdk-input", query)?;
    app.press(&format!("id:cmdk-item-thread-{lane}"))?;
    app.wait_for("id:thread-workbench")?;
    Ok(())
}

#[test]
fn main_chat_renders_and_submits_message_via_fake_hub() -> Result<(), String> {
    let mut app = start_desktop();

    // Direction A v8 lands on `今日` (pure decision board, no bottom chat composer).
    app.wait_for("id:nav-today-badge >> text:6")?;
    assert!(!app.screen().matches("id:composer-input")?);

    // Switch to independent `主对话` route (clean stream without unrelated project source-stack clutter).
    app.press("id:nav-main-chat")?;
    app.wait_for("text:/当前共 6 项等你/")?;
    assert!(!app.screen().matches("id:source-stack")?);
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
fn project_dossier_is_single_column_with_definition_timeline_and_composer() -> Result<(), String> {
    let mut app = start_desktop();

    // Single-column dossier: no `档案 | 线程 | 发件箱 | 动作` tab bar any more.
    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("id:project-dossier")?;
    app.wait_for("当前判断")?;
    app.wait_for("text:/业务状态 · 需关注/")?;
    app.wait_for("text:/系统巡检 · 成功 · 20/")?;
    app.wait_for("text:/最近成功状态页 · 20/")?;
    app.wait_for("事件时间线")?;
    for old_tab in ["tab-status", "tab-threads", "tab-outbox", "tab-actions"] {
        assert!(
            !app.screen().matches(&format!("id:{old_tab}"))?,
            "old tab `{old_tab}` must be gone"
        );
    }
    app.wait_for("text:/排班助手的工作背景与当前边界/")?;
    app.wait_for("text:/分组 · 未分组/")?;
    // Calm editorial column: at most 840pt wide, centred in the stage.
    let column = app
        .screen()
        .layout("id:dossier-definition")?
        .ok_or("dossier column")?
        .bounds;
    assert!(
        column.size.width.0 <= 840.5,
        "column width {}",
        column.size.width.0
    );

    // Patrol from the header; the full patrol page folds under `当前判断`.
    app.press("id:patrol-now-btn")?;
    app.press("id:dossier-patrol-full-toggle")?;
    app.wait_for("text:/本页生成于 20/")?;
    app.wait_for("text:/最新巡检（手动触发）/")?;
    app.wait_for("text:/排班助手项目群/")?;

    // Amber pending outbox strip opens the outbox straight in the `活页`.
    app.wait_for("id:dossier-pending-outbox")?;
    app.press("id:dossier-outbox-ob_harbor_vendor_2")?;
    app.wait_for("id:right-inspector")?;
    app.wait_for("发件箱核对")?;
    app.press("id:inspector-close-btn")?;

    // Inline project definition editing (`Command::ProjectDefinitionSet`).
    app.press("id:dossier-def-edit-btn")?;
    app.wait_for("id:dossier-def-editor")?;
    app.clear("id:dossier-def-editor")?;
    app.type_text(
        "id:dossier-def-editor",
        "港口夜班排班的规则与接口适配，边界：不碰薪资系统。",
    )?;
    app.press("id:dossier-def-save-btn")?;
    app.wait_for("text:/不碰薪资系统/")?;
    app.wait_for("项目定义已保存")?;

    // Day-grouped timeline and filter pills.
    app.wait_for("今天")?;
    app.wait_for("昨天")?;
    app.wait_for("id:tl-event-ev_harbor_prog_tests")?;
    app.press("id:tl-filter-blockers")?;
    app.wait_for("id:tl-event-ev_harbor_blk_vendor")?;
    assert!(!app.screen().matches("id:tl-event-ev_harbor_prog_tests")?);
    app.press("id:tl-filter-decisions")?;
    app.wait_for("id:tl-event-ev_harbor_dec_allowance")?;
    assert!(!app.screen().matches("id:tl-event-ev_harbor_blk_vendor")?);
    app.press("id:tl-filter-all")?;

    // Clicking an event opens its evidence card in the right-hand `活页`.
    app.press("id:tl-event-ev_harbor_blk_vendor")?;
    app.wait_for("id:inspector-event")?;
    app.wait_for("事件原话与出处")?;
    app.wait_for("text:/我们这边下周三前给切换时间/")?;
    app.wait_for("id:inspector-event-open-outbox")?;
    app.press("id:inspector-event-jump-thread")?;
    app.wait_for("id:thread-workbench")?;
    app.wait_for("text:/供应商字段 v2 兼容适配草稿/")?;

    // Thread breadcrumb `<项目>` goes back to the dossier.
    app.press("id:thread-crumb-project")?;
    app.wait_for("id:project-dossier")?;

    // Floating composer: `记一笔决定` with a category writes into the timeline.
    assert!(app.screen().selected("id:dossier-intent-thread")?);
    app.press("id:dossier-intent-note")?;
    app.press("id:note-cat-blocker")?;
    assert!(app.screen().selected("id:note-cat-blocker")?);
    app.type_text(
        "id:dossier-composer-input",
        "门禁系统接口还没开通，夜班打卡对不上",
    )?;
    app.press("id:dossier-composer-send")?;
    app.wait_for("已记入时间线")?;
    app.wait_for("text:/门禁系统接口还没开通/")?;

    // `派活开线程` creates and opens a project thread seeded with the prompt.
    app.press("id:dossier-intent-thread")?;
    app.type_text("id:dossier-composer-input", "帮我整理本周排班变更点")?;
    app.submit("id:dossier-composer-input")?;
    app.wait_for("id:thread-workbench")?;
    app.wait_for("text:/已收到：「帮我整理本周排班变更点」/")?;

    // Second project lands on its own dossier.
    app.press("id:project-proj-ops-handbook")?;
    app.wait_for("id:tl-event-ev_handbook_prog_index")?;
    app.wait_for("巡检索引已更新")?;
    Ok(())
}

#[test]
fn project_one_click_actions_handle_direct_and_confirm_flows() -> Result<(), String> {
    let mut app = start_desktop();

    app.press("id:project-proj-harbor-roster")?;

    // Confirm-gated action (`sync-docs`) asks first, then runs and opens its action thread.
    app.press("id:action-run-sync-docs")?;
    app.wait_for("text:/确认执行「同步文档站」/")?;
    app.press("id:action-confirm-btn")?;
    app.wait_for("动作：同步文档站")?;
    app.wait_for("text:/已在目标节点执行一键动作「同步文档站」/")?;

    // Direct action (`test`) runs immediately from the dossier header without a prompt.
    app.press("id:thread-crumb-project")?;
    app.press("id:action-run-test")?;
    app.wait_for("动作：跑测试")?;
    Ok(())
}

#[test]
fn creating_project_thread_and_switching_preserves_per_lane_drafts() -> Result<(), String> {
    let mut app = start_desktop();

    app.press("id:nav-main-chat")?;
    app.type_text("id:composer-input", "主对话未发送草稿")?;
    app.press("id:project-proj-harbor-roster")?;
    // The dossier has its own floating composer, not the thread composer.
    assert!(!app.screen().matches("id:composer-input")?);

    // `+ 新线程` creates nothing yet: the dossier composer switches to `派活开线程` and takes the
    // focus, so the task is typed first.
    app.clear_commands();
    app.press("id:new-thread-btn")?;
    assert!(app.screen().matches("id:project-dossier")?);
    assert!(app.screen().selected("id:dossier-intent-thread")?);
    assert!(focus_sent(&app, "id:dossier-composer-input")?);
    assert!(!app.screen().shows("新线程 #3"));

    // Sending names the thread after the task and sends it as the first message.
    app.type_text("id:dossier-composer-input", "排查夜班导出格式回归")?;
    app.submit("id:dossier-composer-input")?;
    app.wait_for("id:thread-workbench")?;
    app.wait_for("id:thread-crumb-title")?;
    app.wait_for("text:排查夜班导出格式回归")?;
    app.wait_for("text:/已收到：「排查夜班导出格式回归」/")?;
    assert_eq!(app.screen().input_text("id:composer-input")?, Some(""));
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

    app.press("id:nav-main-chat")?;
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
    let app = start_desktop_on_os(Os::MacOs);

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
    assert!(tray.tooltip.contains("等你 6"), "tooltip: {}", tray.tooltip);
    assert!(
        tray.title.iter().any(|run| run.text.contains("等你 6")),
        "tray title runs: {:?}",
        tray.title
    );
    Ok(())
}

#[test]
fn thread_tool_call_expands_and_opens_diff_inspector_with_split_unified_toggle()
-> Result<(), String> {
    let mut app = start_desktop();

    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.wait_for("text:/编辑 src\\/scheduler\\/overnight.rs/")?;

    // Expand tool call details and open Diff in the unified right `活页` inspector.
    app.press("id:tool-toggle-it_sched_2")?;
    app.wait_for("text:/补齐跨日时间折算与重叠计算/")?;
    app.press("id:tool-open-diff-it_sched_2")?;

    app.wait_for("id:right-inspector")?;
    app.wait_for("变更 Diff")?;
    app.wait_for("Split")?;
    app.press("id:toggle-diff-mode-btn")?;
    app.wait_for("Unified")?;
    app.press("id:toggle-diff-panel-btn")?;
    assert!(!app.screen().matches("id:right-inspector")?);
    Ok(())
}

#[test]
fn thread_workbench_has_one_header_and_controls_in_the_composer_bar() -> Result<(), String> {
    let mut app = start_desktop();

    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.wait_for("修复夜班跨日排班冲突")?;

    // No stacked legacy bars: no parallel-thread tabs, no raw agent / run toolbar.
    for gone in [
        "open-tab-th_harbor_sched",
        "close-tab-th_harbor_sched",
        "agent-opt-default",
        "agent-opt-claude",
        "run-toggle-btn",
    ] {
        assert!(
            !app.screen().matches(&format!("id:{gone}"))?,
            "`{gone}` must be gone"
        );
    }
    assert!(!app.screen().shows("并行线程"));
    // One 48pt header: `<项目> / <线程>`, the branch chip, `活页` (with its changed-file count).
    let header = app
        .screen()
        .layout("id:route-header")?
        .ok_or("thread header")?
        .bounds;
    assert!(
        (header.size.height.0 - 48.0).abs() < 1.0,
        "header {header:?}"
    );
    app.wait_for("id:thread-crumb-project")?;
    app.wait_for("id:thread-branch-chip >> text:⎇ fix/overnight-shift · worktree")?;
    app.wait_for("id:thread-inspector-toggle >> text:/^活页 \\d+$/")?;
    // Idle: no stop, no `继续本轮`; the send button says `发送`.
    assert!(!app.screen().matches("id:thread-header-stop-btn")?);
    assert!(!app.screen().matches("id:stop-run-btn")?);
    assert!(!app.screen().matches("id:resume-run-btn")?);
    // The composer bar carries attach, the agent / model picker, `进度`, `Diff` and send.
    for id in [
        "composer-attach-btn",
        "composer-agent-select",
        "toggle-progress-btn",
        "toggle-diff-panel-btn",
        "composer-send",
    ] {
        app.wait_for(&format!("id:composer-capsule-bar >> id:{id}"))?;
    }
    app.wait_for("id:composer-send >> text:发送")?;

    // Switching threads from the sidebar keeps each thread's draft.
    app.type_text("id:composer-input", "线程一草稿")?;
    app.press("id:sidebar-thread-th_harbor_api")?;
    app.wait_for("text:/供应商字段 v2 兼容适配草稿/")?;
    assert_eq!(app.screen().input_text("id:composer-input")?, Some(""));
    app.press("id:sidebar-thread-th_harbor_sched")?;
    assert_eq!(
        app.screen().input_text("id:composer-input")?,
        Some("线程一草稿")
    );

    // The project crumb leads back to the dossier.
    app.press("id:thread-crumb-project")?;
    app.wait_for("id:project-dossier")?;
    Ok(())
}

#[test]
fn thread_agent_switcher_progress_drawer_and_stop_resume_work() -> Result<(), String> {
    let mut app = start_desktop();

    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.press("id:toggle-progress-btn")?;
    app.wait_for("id:right-inspector")?;
    app.wait_for("text:/修复跨日夜班重叠漏判并补齐测试/")?;

    // Pick agent + model from the composer pill's grouped list, then back to the role default.
    app.press("id:composer-agent-select")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[claude-agent-acp · 默认模型]")?;
    app.wait_for("text:/下次请求将使用 claude-agent-acp，以 ACP 回报为准/")?;
    app.wait_for("id:composer-agent-select >> text:claude-agent-acp · 默认模型")?;
    app.wait_for("text:给 claude-agent-acp 发消息，⌘V 粘贴截图…")?;
    app.press("id:composer-agent-select")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[默认（跟随角色）]")?;
    app.wait_for("text:/下次请求将跟随角色默认配置/")?;
    app.wait_for("id:composer-agent-select >> text:/默认请求/")?;
    Ok(())
}

#[test]
fn cut_off_turn_offers_resume_then_stop_and_interject_while_running() -> Result<(), String> {
    let mut app = start_desktop_with_demo_controls();

    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    assert!(!app.screen().matches("id:resume-run-btn")?);
    app.press("id:interrupt-sim-btn")?;
    app.wait_for("id:resume-run-btn >> text:继续本轮")?;

    // Resumed: `停止` shows in the header and the bar, and send turns into `插话`.
    app.press("id:resume-run-btn")?;
    app.wait_for("id:stop-run-btn")?;
    app.wait_for("id:thread-header-stop-btn")?;
    app.wait_for("id:composer-send >> text:插话")?;
    app.wait_for("text:正在执行本轮，输入可直接插话…")?;
    assert!(!app.screen().matches("id:resume-run-btn")?);

    app.press("id:stop-run-btn")?;
    app.wait_for_gone("id:stop-run-btn", std::time::Duration::from_secs(5))?;
    app.wait_for("id:composer-send >> text:发送")?;
    assert!(!app.screen().matches("id:thread-header-stop-btn")?);
    Ok(())
}

#[test]
fn thread_live_delta_stream_and_html_browser_open_without_embedding() -> Result<(), String> {
    // Default App hides demo simulation buttons and exposes both inspector preview + browser fallback.
    let mut normal = start_desktop();
    open_thread(&mut normal, "th_harbor_sched", "修复夜班")?;
    assert!(normal.screen().enabled("id:stream-sim-btn").is_err());
    normal.wait_for(
        "text:/在活页预览 \\/workspace\\/harbor-roster\\/reports\\/shift-audit\\.html/",
    )?;
    normal.press("id:open-html-browser-btn-0")?;
    // N10: nonexistent local HTML path is safely refused instead of invoking the OS opener.
    normal.wait_for("text:/本地 HTML 文件不存在：.*shift-audit.html/")?;

    // With explicit demo controls switch enabled, live Delta/Snapshot probe heals Markdown fences.
    let mut demo = start_desktop_with_demo_controls();
    open_thread(&mut demo, "th_harbor_sched", "修复夜班")?;
    demo.press("id:stream-sim-btn")?;
    demo.wait_for("text:/macOS 冷启/")?;
    demo.wait_for("text:/heal_tail/")?;
    Ok(())
}

#[test]
fn outbox_edit_preflight_and_approve_locks_hash_and_updates_waiting_count() -> Result<(), String> {
    use ut_client::fake_hub::FakeHub;
    use ut_protocol::api::types::OutboxId;

    let mut app = start_desktop();
    let demo_hub = FakeHub::demo();
    let orig_ob = &demo_hub.outbox[&OutboxId::from("ob_harbor_vendor_2")];
    let orig_hash_prefix = &orig_ob.content_hash[..8];
    let edited_text = format!("{}（改稿确认）", orig_ob.text);
    let expected_new_hash = ut_client::fake_hub::compute_outbox_hash(
        orig_ob.identity,
        orig_ob.channel,
        &orig_ob.target.display,
        &orig_ob.meta,
        &edited_text,
    );
    let expected_new_prefix = &expected_new_hash[..8];
    assert_ne!(orig_hash_prefix, expected_new_prefix);

    // Pending outbox lives in the dossier's amber strip and is reviewed in the `活页`.
    app.press("id:project-proj-harbor-roster")?;
    app.press("id:dossier-outbox-ob_harbor_vendor_2")?;
    app.wait_for("id:right-inspector")?;
    app.wait_for(&format!("text:/{orig_hash_prefix}/"))?;
    app.wait_for("v1")?;

    app.press("id:inspector-outbox-preflight-btn")?;
    app.wait_for("发送前检查已通过")?;
    // A saved preflight must disappear as soon as the editor diverges.
    app.type_text("id:inspector-outbox-editor", "（改稿确认）")?;
    app.wait_for("id:inspector-outbox-save-btn")?;

    assert!(!app.screen().matches("发送前检查已通过")?);
    assert!(!app.screen().enabled("id:inspector-outbox-preflight-btn")?);
    // Save edit -> bumps draft_version to v2 and locks the new content_hash prefix.
    app.press("id:inspector-outbox-save-btn")?;
    app.wait_for("v2")?;
    app.wait_for(&format!("text:/{expected_new_prefix}/"))?;
    assert!(app.screen().enabled("id:outbox-one-click-send")?);

    app.press("id:inspector-outbox-preflight-btn")?;
    app.wait_for("发送前检查已通过")?;

    app.press("id:outbox-one-click-send")?;
    app.press("id:nav-today")?;
    app.wait_for("id:nav-today-badge >> text:5")?;
    Ok(())
}

#[test]
fn outbox_awaiting_auth_and_unknown_follow_outbox_retryable_policy() -> Result<(), String> {
    let mut app = start_desktop();

    app.wait_for("id:today-band-decisions >> text:6")?;

    // `Unknown` card explicitly warns "可能已发出" and permits manual retry per `policy::outbox_retryable`.
    app.press("id:today-action-outbox-failed-ob_harbor_unknown_4")?;
    app.wait_for("id:nav-today-badge >> text:6")?;
    app.wait_for("text:/可能已发出/")?;
    assert!(app.screen().enabled("id:inspector-outbox-retry-btn")?);
    app.press("id:inspector-outbox-retry-btn")?;
    app.wait_for("text:/已批待发/")?;

    // `AwaitingAuth` allows retry and clears waiting item once queued for resend.
    app.wait_for("id:nav-today-badge >> text:5")?;
    app.press("id:project-proj-harbor-roster")?;
    app.press("id:dossier-outbox-ob_harbor_auth_3")?;
    app.wait_for("id:inspector-outbox-retry-btn")?;
    assert!(app.screen().enabled("id:inspector-outbox-retry-btn")?);
    app.press("id:inspector-outbox-retry-btn")?;
    app.press("id:nav-today")?;
    app.wait_for("id:nav-today-badge >> text:4")?;
    Ok(())
}

#[test]
fn waiting_list_handles_ask_reply_review_ack_and_optimistic_lock_conflict() -> Result<(), String> {
    // Normal App hides the demo conflict simulator button and exposes user-editable reject reason.
    let mut normal = start_desktop();
    normal.press("id:nav-waiting")?;
    assert!(normal.screen().enabled("id:appr-sim-conflict-btn").is_err());
    normal.type_text("id:appr-reject-reason-input", "时间改到下周")?;
    normal.press("id:appr-reject-btn")?;
    normal.wait_for("等你 5")?;

    let mut app = start_desktop_with_demo_controls();

    app.press("id:nav-waiting")?;
    app.wait_for("text:/以我名义发送邮件给 供应商联系人/")?;

    // Trigger stale draft conflict -> approving hits Conflict and shows server latest banner.
    app.press("id:appr-sim-conflict-btn")?;
    app.press("id:appr-approve-btn")?;
    app.wait_for("text:/草稿冲突（最新版 v2）/")?;
    assert!(!app.screen().enabled("id:appr-approve-btn")?);

    // Acknowledge latest version -> re-enables approve and completes cleanly.
    app.press("id:conflict-ack-btn")?;
    assert!(app.screen().enabled("id:appr-approve-btn")?);
    app.press("id:appr-approve-btn")?;
    app.wait_for("等你 5")?;

    // Filter to Ask card and submit reply.
    app.press("id:waiting-filter-asks")?;
    app.wait_for("text:/夜班跨日津贴按起算日还是结束日归属/")?;
    app.type_text("id:appr-reply-input", "按起算日归属")?;
    app.press("id:appr-reply-btn")?;
    app.wait_for("等你 4")?;

    // Filter to Review verdict card and acknowledge.
    app.press("id:waiting-filter-reviews")?;
    app.wait_for("text:/src\\/vendor.rs:48/")?;
    app.press("id:appr-ack-btn")?;
    app.wait_for("等你 3")?;
    Ok(())
}

#[test]
fn seat_status_shows_fallback_waiting_on_mac_and_blocked_readonly_mode() -> Result<(), String> {
    let mut normal = start_desktop();
    normal.press("id:nav-seat")?;
    assert!(normal.screen().enabled("id:sim-seat-fallback").is_err());

    let mut app = start_desktop_with_demo_controls();

    app.press("id:nav-seat")?;
    app.wait_for("text:/当前在首选机器（Mac）/")?;

    // Switch to VPS fallback -> displays fallback slot + local-only "等 Mac" file list.
    app.press("id:sim-seat-fallback")?;
    app.wait_for("text:/兜底期/")?;
    app.wait_for("text:/local-notes\\/shift-private.md/")?;

    // Switch to Blocked -> shows 等 agy / 等 Mac and makes Main Chat composer read-only.
    app.press("id:sim-seat-blocked")?;
    app.wait_for("text:/等 agy/")?;
    app.press("id:nav-main-chat")?;
    app.wait_for("text:/席位受阻：当前席位线程只读/")?;
    app.type_text("id:composer-input", "受阻时不可发")?;
    assert!(!app.screen().enabled("id:composer-send")?);

    // Restore Mac primary -> composer becomes enabled again.
    app.press("id:nav-seat")?;
    app.press("id:sim-seat-primary")?;
    app.press("id:nav-main-chat")?;
    assert!(app.screen().enabled("id:composer-send")?);
    Ok(())
}

#[test]
fn pairing_flow_generates_invite_pairs_with_demo_keystore_and_unpairs() -> Result<(), String> {
    let mut app = start_desktop();

    app.press("id:nav-pairing")?;
    app.wait_for("text:/演示模式：当前连接本机内存假主/")?;
    app.wait_for("text:/内存模拟存储，未写入系统钥匙串/")?;

    // Generate one-time invite link from hub (must carry canonical 32-hex hub_id and pub).
    app.press("id:pair-invite-btn")?;
    app.wait_for("text:/untread:\\/\\/pair\\?hub=0123456789abcdef0123456789abcdef.*&pub=/")?;

    // Paste valid one-time pairing link for the second registered demo hub (tests full G5 hub switch).
    app.type_text(
        "id:pair-link-input",
        "untread://pair?hub=11111111111111111111111111111111&relay=ws://127.0.0.1:7841/v1/api&pub=QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=#demo-invite-secret-02",
    )?;
    app.press("id:pair-submit-btn")?;
    app.wait_for("text:/配对成功（演示模式 · 设备 dev_.*私钥存于内存模拟存储）/")?;
    app.wait_for("text:/11111111111111111111111111111111/")?;

    // Unpair deletes private key + G5 cache cleanly and enters terminal Unpaired state (N9).
    app.press("id:unpair-btn")?;
    app.wait_for("text:/已解除配对并清除本机演示密钥与缓存/")?;
    app.wait_for("已解除配对")?;
    assert!(!app.screen().enabled("id:pair-invite-btn")?);
    assert!(!app.screen().enabled("id:unpair-btn")?);

    // N9: after unpair, navigating back to main chat shows unpaired banner and disables input & send!
    app.press("id:nav-main-chat")?;
    app.wait_for("text:/本机已解除配对：输入与发送已禁用/")?;
    assert!(!app.screen().enabled("id:composer-input")?);
    assert!(!app.screen().enabled("id:composer-send")?);
    Ok(())
}

#[test]
fn pairing_screen_surfaces_g5_wrong_hub_refusal_without_silent_fallback() -> Result<(), String> {
    // Simulation button is hidden in default App without UT_DEMO_CONTROLS.
    let mut normal = start_desktop();
    normal.press("id:nav-pairing")?;
    assert!(normal.screen().enabled("id:sim-wrong-hub-btn").is_err());

    let mut app = start_desktop_with_demo_controls();
    app.press("id:nav-pairing")?;
    app.press("id:sim-wrong-hub-btn")?;
    app.wait_for("text:/目标主端与本机已配对主端不一致/")?;
    app.wait_for("text:/99999999999999999999999999999999/")?;
    app.wait_for("主不匹配")?;
    Ok(())
}

#[test]
fn pairing_screen_revokes_device_and_tray_menu_shows_seat_and_quick_jumps() -> Result<(), String> {
    let mut app = start_desktop_on_os(Os::MacOs);

    // Verify enhanced tray menu carries waiting count, seat summary, and quick jumps.
    let tray = app
        .screen()
        .commands()
        .iter()
        .rev()
        .find_map(|(_, cmd)| {
            if let Command::Desktop(desktop_cmd) = cmd
                && let DesktopCommand::SetTray(Some(tray)) = desktop_cmd.as_ref()
            {
                Some(tray.clone())
            } else {
                None
            }
        })
        .expect("tray command");
    assert!(
        tray.tooltip.contains("Mac 节点 · 主 agy"),
        "tooltip: {}",
        tray.tooltip
    );
    assert!(tray.menu.len() >= 6, "menu items: {}", tray.menu.len());

    // Trigger global hotkey focus bridge and ensure window receives show/focus commands.
    ut_app::trigger_hotkey_focus();
    app.press("id:nav-pairing")?;
    let has_focus_cmd = app.screen().commands().iter().any(|(_, cmd)| {
        matches!(
            cmd,
            Command::Desktop(d)
                if matches!(
                    d.as_ref(),
                    DesktopCommand::Request(WindowRequest::Show | WindowRequest::Focus)
                )
        )
    });
    assert!(
        has_focus_cmd,
        "global hotkey trigger must emit desktop Show/Focus command"
    );

    // Revoke a paired device from the Pairing screen.
    app.press("id:device-remove-node-vps-fallback")?;
    app.wait_for("text:/已移除并吊销该设备/")?;
    Ok(())
}

#[test]
#[should_panic(expected = "real desktop profile dir")]
fn test_build_guard_blocks_default_startup_from_touching_host_profile_or_keychain() {
    let _ = ut_client::app_state::DesktopAppState::startup();
}

#[test]
fn startup_with_keychain_error_falls_back_cleanly_to_demo_ui() -> Result<(), String> {
    let dir = tempfile::TempDir::new().expect("temp profile dir");
    let mut app = start_desktop_with_backend(
        Root::of::<ut_app::App>(),
        Environment::default(),
        dir,
        Err(KeystoreError::UnavailableBackend),
    );
    app.press("id:nav-pairing")?;
    app.wait_for("id:pairing-demo-banner")?;
    Ok(())
}

// ============================================================================
// Direction A v8 Headless UI Flows (PR 4)
// ============================================================================

#[test]
fn today_route_opens_outbox_in_right_inspector_and_supports_ai_revise_and_one_click_send()
-> Result<(), String> {
    let mut app = start_desktop();

    // 1. Starts on `今日` without a bottom chat composer and shows all 6 pending items
    //    with synced running / pending-review counts matching the sidebar quick-jump button.
    app.wait_for("text:2 个项目 · 1 条待复核")?;
    app.wait_for("待复核 1")?;
    assert!(!app.screen().matches("id:composer-input")?);

    // Switch cross-project board tabs (`需关注` -> `全部项目` -> `按分组`).
    app.press("id:board-tab-all")?;
    app.wait_for("id:today-project-proj-ops-handbook")?;
    app.press("id:board-tab-grouped")?;
    app.wait_for("id:today-project-proj-harbor-roster")?;
    app.press("id:board-tab-attention")?;

    // 2. Click `核对` on the owner-identity vendor email -> opens right `活页` without leaving `今日`.
    app.press("id:today-action-approval-ap_send_vendor")?;
    app.wait_for("id:right-inspector")?;
    app.wait_for("发件箱核对")?;
    app.wait_for("以我名义发出")?;
    app.wait_for("v1")?;
    // Still on `今日`!
    app.wait_for("id:nav-today-badge >> text:6")?;

    // Toggle inspector width presets (`⅔` then back to `½`).
    app.press("id:inspector-width-wide")?;
    assert!(app.screen().selected("id:inspector-width-wide")?);
    app.press("id:inspector-width-half")?;
    assert!(app.screen().selected("id:inspector-width-half")?);

    // 3. Manual edit reveals sticky `保存手改` only while dirty; saving bumps to v2 and hides it.
    assert!(!app.screen().matches("id:inspector-outbox-save-btn")?);
    app.type_text("id:inspector-outbox-editor", "（人工微调）")?;
    app.wait_for("id:inspector-outbox-save-btn")?;
    app.press("id:inspector-outbox-save-btn")?;
    app.wait_for("v2")?;
    assert!(!app.screen().matches("id:inspector-outbox-save-btn")?);

    // 4. Inline AI draft revision via quick chip (`更简短`) bumps draft_version to v3 and refreshes hash
    //    without showing coarse whole-paragraph diff noise (previous versions remain in revision history).
    app.press("id:outbox-ai-chip-short")?;
    app.wait_for("v3")?;
    app.wait_for("id:toast-banner")?;
    assert!(!app.screen().matches("id:outbox-ai-diff")?);

    // 5. One-click send performs dry-run preflight + hash-lock verification + approve/send cleanly.
    app.press("id:outbox-one-click-send")?;
    app.wait_for("id:nav-today-badge >> text:5")?;

    // 6. Clicking an Ask item opens Approval inspector right on `今日`, allowing direct reply.
    app.press("id:today-action-approval-ap_ask_shift")?;
    app.wait_for("text:/夜班跨日津贴按起算日还是结束日归属/")?;
    app.type_text("id:appr-reply-input", "按起算日归属")?;
    app.press("id:appr-reply-btn")?;
    app.wait_for("id:nav-today-badge >> text:4")?;

    // Close inspector cleanly.
    app.press("id:inspector-close-btn")?;
    assert!(!app.screen().matches("id:right-inspector")?);
    Ok(())
}

#[test]
fn sidebar_group_collapse_filter_active_only_and_running_popover_work() -> Result<(), String> {
    let mut app = start_desktop_with_demo_controls();

    // 1. Assign a custom group (`核心工程`) to `港口排班助手` so sidebar shows 2 distinct groups:
    //    the group picker is a dropdown; only `新建分组…` asks for a name, focused.
    app.press("id:project-proj-harbor-roster")?;
    assert!(!app.screen().matches("id:project-group-input")?);
    app.press("id:project-group-select")?;
    app.wait_for("role:listbox")?;
    app.wait_for("role:option[未分组]")?;
    app.clear_commands();
    app.press("role:option[新建分组…]")?;
    app.wait_for("id:project-group-input")?;
    app.type_text("id:project-group-input", "核心工程")?;
    app.press("id:project-group-save-btn")?;
    app.wait_for("id:group-toggle-核心工程")?;
    app.wait_for("id:group-toggle-未分组")?;

    // 2. Collapse group `核心工程` -> hides `港口排班助手`; expand again -> visible.
    app.press("id:group-toggle-核心工程")?;
    assert!(!app.screen().matches("id:project-proj-harbor-roster")?);
    app.press("id:group-toggle-核心工程")?;
    app.wait_for("id:project-proj-harbor-roster")?;

    // 3. Opening the project already revealed its threads under it; exceeding 4 threads folds
    //    cleanly behind `全部 N 条线程`.
    app.wait_for("id:sidebar-thread-th_harbor_sched")?;
    app.wait_for("id:sidebar-thread-th_harbor_api")?;
    for n in 0..3 {
        // `+ 新线程` focuses the dossier composer; the typed task opens the thread.
        app.press("id:new-thread-btn")?;
        app.type_text(
            "id:dossier-composer-input",
            &format!("补一条排班回归用例 {n}"),
        )?;
        app.submit("id:dossier-composer-input")?;
        app.wait_for("id:thread-workbench")?;
        app.press("id:thread-crumb-project")?;
    }
    app.wait_for("全部 5 条线程")?;
    app.press("id:show-all-threads-proj-harbor-roster")?;
    app.wait_for("收起线程")?;
    app.press("id:show-all-threads-proj-harbor-roster")?;
    app.wait_for("全部 5 条线程")?;

    // 4. Keyword filter narrows tree to matching project, then clearing restores both.
    app.type_text("id:sidebar-filter-input", "文档")?;
    assert!(!app.screen().matches("id:project-proj-harbor-roster")?);
    app.wait_for("id:project-proj-ops-handbook")?;
    app.clear("id:sidebar-filter-input")?;
    app.wait_for("id:project-proj-harbor-roster")?;

    // 5. `仅看活跃` hides calm `巡检文档库` and keeps active `港口排班助手`.
    app.press("id:sidebar-active-only-btn")?;
    assert!(!app.screen().matches("id:project-proj-ops-handbook")?);
    app.wait_for("id:project-proj-harbor-roster")?;
    app.press("id:sidebar-active-only-btn")?;
    app.wait_for("id:project-proj-ops-handbook")?;

    // 5b. Pinning calm `巡检文档库` hoists it to `已置顶` and keeps it visible under `仅看活跃`;
    //     low-frequency project actions live behind one quiet menu.
    app.press("id:project-more-proj-ops-handbook")?;
    app.press("id:project-more-pin")?;
    app.wait_for("id:group-toggle-已置顶")?;
    app.press("id:sidebar-active-only-btn")?;
    app.wait_for("id:project-proj-ops-handbook")?;
    app.wait_for("id:project-proj-harbor-roster")?;
    app.press("id:project-proj-ops-handbook")?;
    app.wait_for("id:project-pin-btn >> text:已置顶")?;
    app.press("id:project-pin-btn")?;
    app.wait_for("id:project-pin-btn >> text:置顶")?;
    assert!(!app.screen().matches("id:project-proj-ops-handbook")?);
    app.press("id:sidebar-active-only-btn")?;
    app.wait_for("id:project-proj-ops-handbook")?;

    // 6. Running/review quick-jump popover distinguishes running vs review counts and jumps cleanly.
    app.wait_for("待复核 1")?;
    app.press("id:running-popover-btn")?;
    app.wait_for("id:running-popover")?;
    app.wait_for("id:running-popover >> text:/待复核/")?;
    app.wait_for("id:running-jump-th_harbor_api")?;
    app.press("id:running-jump-th_harbor_api")?;
    app.wait_for("text:/供应商字段 v2 兼容适配草稿/")?;
    assert!(!app.screen().matches("id:running-popover")?);

    // 7. Starting a run on the review thread itself transitions to `review == 0, running == 1`
    //    (`运行中 1` in sidebar and `1 条线程运行中` on `今日`); starting another thread while
    //    `th_harbor_api` is back in review shows `动态 2` and `1 条运行中 · 1 条待复核`.
    app.press("id:interrupt-sim-btn")?;
    app.press("id:resume-run-btn")?;
    app.wait_for("运行中 1")?;
    app.press("id:nav-today")?;
    app.wait_for("text:2 个项目 · 1 条运行中")?;
    // The board names it next to the group.
    app.wait_for("id:today-running-proj-harbor-roster >> text:运行中 1")?;

    app.press("id:sidebar-thread-th_harbor_api")?;
    app.press("id:stop-run-btn")?;
    app.wait_for("待复核 1")?;
    app.press("id:sidebar-thread-th_harbor_sched")?;
    app.press("id:interrupt-sim-btn")?;
    app.press("id:resume-run-btn")?;
    app.wait_for("动态 2")?;
    app.press("id:nav-today")?;
    app.wait_for("text:2 个项目 · 1 条运行中 · 1 条待复核")?;
    Ok(())
}

#[test]
fn html_artifact_opens_in_inspector_webview_with_browser_fallback() -> Result<(), String> {
    let mut app = start_desktop();

    // 1. Missing HTML artifact opens inspector in HTML Preview tab with graceful error + browser fallback.
    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.press("id:open-html-btn-0")?;
    app.wait_for("id:right-inspector")?;
    app.wait_for("id:inspector-html-error")?;
    app.wait_for("id:inspector-html-browser-btn")?;

    // 2. Real local standalone HTML artifact renders inside the sandboxed `<WebView>` container.
    let html_dir = tempfile::TempDir::new().expect("temp html dir");
    let html_file = html_dir.path().join("audit-report.html");
    std::fs::write(
        &html_file,
        "<!doctype html><html><body><h1>港口排班审计</h1><p>全部通过</p></body></html>",
    )
    .expect("write temp html artifact");

    app.press("id:nav-main-chat")?;
    assert!(!app.screen().matches("id:right-inspector")?);
    app.type_text(
        "id:composer-input",
        &format!("请预览报告 `{}`", html_file.display()),
    )?;
    app.press("id:composer-send")?;
    app.wait_for("id:open-html-btn-0")?;
    app.press("id:open-html-btn-0")?;
    app.wait_for("id:inspector-html-webview")?;
    app.wait_for("id:inspector-html-browser-btn")?;

    // 3. Companion "系统浏览器打开" fallback still works cleanly (recorded without spawning OS browser),
    //    and switching to Diff tab then back to HTML 预览 preserves the previewed artifact.
    app.press("id:inspector-tab-diff")?;
    app.wait_for("id:diff-inspector-title")?;
    app.press("id:inspector-tab-html")?;
    app.wait_for("id:inspector-html-webview")?;
    app.press("id:inspector-html-browser-btn")?;
    app.wait_for("text:/已交由系统浏览器打开/")?;
    Ok(())
}

#[test]
fn command_palette_and_theme_toggle_work() -> Result<(), String> {
    let mut app = start_desktop();

    // 1. Light/Dark: a moon in the light, a sun in the dark; the mark stays in both.
    app.wait_for("id:brand-logo")?;
    app.wait_for("label:切换夜间模式")?;
    app.press("id:toggle-theme-btn")?;
    app.wait_for("label:切换日间模式")?;
    app.wait_for("id:brand-logo")?;
    app.press("id:toggle-theme-btn")?;
    app.wait_for("label:切换夜间模式")?;

    // 2. Open `⌘K` (typing goes straight into the focused field); a non-empty query is cleared
    //    by the first Escape, and the second closes.
    app.clear_commands();
    app.press("id:open-cmdk-btn")?;
    app.wait_for("id:cmdk-overlay")?;
    assert!(
        focus_sent(&app, "id:cmdk-input")?,
        "⌘K must focus its field"
    );
    app.type_text("id:cmdk-input", "主对话")?;
    app.press_key("Escape")?;
    assert!(app.screen().matches("id:cmdk-overlay")?);
    assert_eq!(app.screen().input_text("id:cmdk-input")?, Some(""));
    app.press_key("Escape")?;
    assert!(!app.screen().matches("id:cmdk-overlay")?);

    app.press("id:open-cmdk-btn")?;
    app.wait_for("id:cmdk-overlay")?;
    app.type_text("id:cmdk-input", "主对话")?;
    app.wait_for("id:cmdk-item-route-main_chat")?;
    app.press("id:cmdk-item-route-main_chat")?;
    assert!(!app.screen().matches("id:cmdk-overlay")?);
    app.wait_for("text:/当前共 6 项等你/")?;

    // 3. Re-open palette, search for `巡检文档库`, submit with Enter -> jumps to its dossier.
    app.press("id:open-cmdk-btn")?;
    app.wait_for("id:cmdk-overlay")?;
    app.type_text("id:cmdk-input", "巡检文档库")?;
    app.submit("id:cmdk-input")?;
    assert!(!app.screen().matches("id:cmdk-overlay")?);
    app.wait_for("id:project-dossier")?;
    app.wait_for("巡检索引已更新")?;

    // 4. Dispatch a brand-new thread via the dossier's floating `派活开线程` composer.
    app.type_text("id:dossier-composer-input", "帮我整理本周发布说明变更点")?;
    app.press("id:dossier-composer-send")?;
    app.wait_for("text:/已收到：「帮我整理本周发布说明变更点」/")?;
    Ok(())
}

// ============================================================================
// Direction A v8 faithful folio (PR 13): today bands, dossier, inspector, ⌘K KB
// ============================================================================

#[test]
fn today_shows_live_work_and_main_chat_reveals_briefing_without_losing_input() -> Result<(), String>
{
    let mut app = start_desktop();

    // Verify the rendered order, not just the presence of the live sections.
    let mut previous_y = f32::NEG_INFINITY;
    for band in ["decisions", "projects", "misc"] {
        let id = format!("id:today-band-{band}");
        app.wait_for(&id)?;
        let bounds = app.screen().layout(&id)?.ok_or(id)?.bounds;
        assert!(bounds.origin.y.0 > previous_y, "{band}: {bounds:?}");
        previous_y = bounds.origin.y.0;
    }
    app.wait_for("待你定夺")?;
    app.wait_for("未归项事件")?;
    assert!(!app.screen().matches("text:早报")?);
    assert!(!app.screen().matches("id:briefing-verdict")?);

    app.press("id:nav-main-chat")?;
    app.wait_for("id:composer-input")?;
    app.type_text("id:composer-input", "看完再写")?;
    assert!(!app.screen().matches("id:briefing-verdict")?);
    app.press("id:main-briefing-toggle")?;
    app.wait_for("id:main-briefing >> text:/排班接口字段变更仍卡在供应商确认/")?;
    app.wait_for("text:/今日宜先回信/")?;
    app.press("id:briefing-refresh-btn")?;
    app.wait_for("早报已刷新")?;
    app.wait_for(r"text:/6 件事等你定夺，\d+ 个卡点未消解/")?;
    app.press("id:main-briefing-toggle")?;
    app.wait_for_gone("id:briefing-verdict", std::time::Duration::from_secs(3))?;
    assert_eq!(
        app.screen().input_text("id:composer-input")?,
        Some("看完再写")
    );
    app.press("id:nav-today")?;

    // `项目` board: four tabs with live counts and a 7-day activity strip per row.
    app.wait_for("text:/^需关注 \\d+$/")?;
    app.wait_for("text:/^今日有动静 \\d+$/")?;
    app.wait_for("全部项目 2")?;
    app.wait_for("按分组")?;
    app.wait_for("id:today-spark-proj-harbor-roster")?;
    app.press("id:board-tab-today")?;
    assert!(app.screen().selected("id:board-tab-today")?);
    app.wait_for("id:today-project-proj-harbor-roster")?;
    app.press("id:board-tab-all")?;
    app.wait_for("id:today-project-proj-ops-handbook")?;
    app.wait_for("id:today-project-proj-ops-handbook >> text:/1 份发布说明待校对/")?;
    assert!(!app.screen().matches("text:/运维手册与发布校对工作区/")?);
    app.press("id:board-tab-grouped")?;
    app.wait_for("未分组")?;
    app.press("id:board-tab-attention")?;

    // `未归项事件`: open evidence in the `活页`, then file it into a project in one click.
    app.wait_for("id:misc-event-ev_misc_supplier_call")?;
    app.press("id:misc-event-ev_misc_supplier_call")?;
    app.wait_for("id:inspector-event")?;
    app.wait_for("text:/月底对账还按原来的口径走吗/")?;
    app.wait_for("id:inspector-event-assign-menu")?;
    app.wait_for("id:inspector-event-dismiss")?;
    app.press("id:inspector-close-btn")?;

    // `归入项目…` is one compact dropdown per row, never a row of per-project chips.
    assert!(
        !app.screen()
            .matches("id:misc-assign-ev_misc_badge_renewal-proj-ops-handbook")?
    );
    let trigger = app
        .screen()
        .layout("id:misc-assign-ev_misc_badge_renewal")?
        .ok_or("assign trigger")?
        .bounds;
    assert!(trigger.size.width.0 <= 120.0, "trigger {trigger:?}");
    let row_before = height_of(&app, "id:misc-row-ev_misc_badge_renewal")?;
    app.press("id:misc-assign-ev_misc_badge_renewal")?;
    app.wait_for("role:listbox")?;
    assert!((height_of(&app, "id:misc-row-ev_misc_badge_renewal")? - row_before).abs() < 0.5);
    app.press("role:option[巡检文档库]")?;
    app.wait_for("已归入「巡检文档库」")?;
    assert!(!app.screen().matches("id:misc-row-ev_misc_badge_renewal")?);

    // The filed event now sits on that project's timeline.
    app.press("id:board-tab-all")?;
    app.press("id:today-project-proj-ops-handbook")?;
    app.wait_for("id:tl-event-ev_misc_badge_renewal")?;
    Ok(())
}

#[test]
fn inspector_width_presets_coexist_with_outbox_revise_and_artifact_tabs() -> Result<(), String> {
    let mut app = start_desktop();

    // Outbox in the `活页`: `½` (55%) by default, `⅔` (70%) on demand.
    app.press("id:today-action-approval-ap_send_vendor")?;
    app.wait_for("id:right-inspector")?;
    assert!(app.screen().selected("id:inspector-width-half")?);
    let ratio = |app: &TestDesktop| -> Result<f32, String> {
        let screen = app.screen();
        let stage = screen.layout("id:main-stage")?.ok_or("stage")?.bounds;
        let insp = screen
            .layout("id:right-inspector")?
            .ok_or("inspector")?
            .bounds;
        Ok(insp.size.width.0 / stage.size.width.0)
    };
    let half = ratio(&app)?;
    assert!((half - 0.55).abs() < 0.02, "½ preset ratio {half}");
    app.press("id:inspector-width-wide")?;
    assert!(app.screen().selected("id:inspector-width-wide")?);
    assert!(!app.screen().selected("id:inspector-width-half")?);
    let wide = ratio(&app)?;
    assert!((wide - 0.70).abs() < 0.02, "⅔ preset ratio {wide}");

    // AI revise still works cleanly at the wide preset without coarse paragraph diff blocks.
    app.press("id:outbox-ai-chip-short")?;
    app.wait_for("v2")?;
    assert!(!app.screen().matches("id:outbox-ai-diff")?);

    // The preset sticks when the `活页` switches to thread artifacts (Diff / Progress).
    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.press("id:thread-inspector-toggle")?;
    app.wait_for("id:inspector-tab-diff")?;
    assert!(app.screen().selected("id:inspector-width-wide")?);
    app.press("id:inspector-tab-progress")?;
    app.wait_for("id:progress-summary")?;
    app.press("id:inspector-width-half")?;
    assert!(app.screen().selected("id:inspector-width-half")?);
    app.press("id:thread-inspector-toggle")?;
    assert!(!app.screen().matches("id:right-inspector")?);
    Ok(())
}

#[test]
fn command_palette_searches_kb_live_and_opens_hit_in_inspector() -> Result<(), String> {
    let mut app = start_desktop();

    app.press("id:open-cmdk-btn")?;
    app.wait_for("id:cmdk-overlay")?;

    // One char: no KB section yet.
    app.type_text("id:cmdk-input", "排")?;
    assert!(!app.screen().matches("id:cmdk-kb-section")?);

    // Two+ chars: live `Query::KbSearch` against ut-kb, with engine / freshness indicator.
    app.type_text("id:cmdk-input", "班 规则")?;
    app.wait_for("id:cmdk-kb-section")?;
    app.wait_for("知识库")?;
    app.wait_for("text:/演示数据 · 实时/")?;
    app.wait_for("id:cmdk-kb-0-kb_doc_shift_rules")?;
    app.wait_for("text:/跨日夜班的归属规则/")?;

    // Picking the hit closes the palette and opens a read-only quote card in the `活页`.
    app.press("id:cmdk-kb-0-kb_doc_shift_rules")?;
    assert!(!app.screen().matches("id:cmdk-overlay")?);
    app.wait_for("id:inspector-kb-hit")?;
    app.wait_for("知识库 · 只读")?;
    app.wait_for("排班规则手册 v3")?;
    app.wait_for("text:/跨日夜班以起算日为准/")?;

    // No match: honest empty state.
    app.press("id:open-cmdk-btn")?;
    app.type_text("id:cmdk-input", "不存在的条目")?;
    app.wait_for("id:cmdk-kb-empty")?;
    Ok(())
}

// ============================================================================
// EGM audit P0 / P1 closure (PR 17)
// ============================================================================

fn height_of(app: &TestDesktop, selector: &str) -> Result<f32, String> {
    Ok(app
        .screen()
        .layout(selector)?
        .ok_or_else(|| format!("{selector} not laid out"))?
        .bounds
        .size
        .height
        .0)
}

#[test]
fn command_palette_rows_have_height_keyboard_nav_and_backdrop_dismiss() -> Result<(), String> {
    let mut app = start_desktop();

    // P0-1: the result list has a definite height, so rows are really laid out (not 0 pt).
    app.press("id:open-cmdk-btn")?;
    app.wait_for("id:cmdk-overlay")?;
    assert!(height_of(&app, "id:cmdk-results")? > 100.0);
    assert!(height_of(&app, "id:cmdk-item-route-today")? > 0.0);
    app.type_text("id:cmdk-input", "排班 规则")?;
    app.wait_for("id:cmdk-kb-0-kb_doc_shift_rules")?;
    assert!(height_of(&app, "id:cmdk-kb-0-kb_doc_shift_rules")? > 0.0);

    // ↑ / ↓ move the highlight (wrapping); Enter opens the highlighted row.
    app.clear("id:cmdk-input")?;
    app.wait_for("id:cmdk-item-route-today")?;
    assert!(app.screen().selected("id:cmdk-item-route-today")?);
    app.press_key("down")?;
    assert!(app.screen().selected("id:cmdk-item-route-main_chat")?);
    assert!(!app.screen().selected("id:cmdk-item-route-today")?);
    app.press_key("up")?;
    app.press_key("up")?;
    assert!(
        !app.screen().selected("id:cmdk-item-route-today")?,
        "↑ on the first row wraps to the last"
    );
    app.press_key("down")?;
    app.press_key("down")?;
    assert!(app.screen().selected("id:cmdk-item-route-main_chat")?);
    app.submit("id:cmdk-input")?;
    assert!(!app.screen().matches("id:cmdk-overlay")?);
    app.wait_for("text:/当前共 6 项等你/")?;

    // A press on the card stays in the palette; a press on the scrim outside closes it.
    app.press("id:open-cmdk-btn")?;
    app.wait_for("id:cmdk-overlay")?;
    app.press("id:cmdk-card")?;
    assert!(app.screen().matches("id:cmdk-overlay")?);
    app.press_at(
        "id:cmdk-backdrop",
        nsh_engine::Point::new(Points(12.0), Points(12.0)),
    )?;
    assert!(!app.screen().matches("id:cmdk-overlay")?);
    Ok(())
}

#[test]
fn toast_sits_under_the_top_bar_clear_of_composers_and_expires() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("id:project-dossier")?;
    app.press("id:patrol-now-btn")?;
    app.wait_for("id:toast-banner")?;

    // P0-4: top-right under the top bar, never over the bottom composer's send button.
    let toast = app
        .screen()
        .layout("id:toast-banner")?
        .ok_or("toast")?
        .bounds;
    assert!(
        (toast.origin.y.0 - 56.0).abs() < 0.5,
        "toast y {}",
        toast.origin.y.0
    );
    let send = app
        .screen()
        .layout("id:dossier-composer-send")?
        .ok_or("dossier send")?
        .bounds;
    assert!(
        toast.origin.y.0 + toast.size.height.0 < send.origin.y.0,
        "toast must stay above the composer"
    );
    // P1-3: a transient toast is not mirrored into a permanent notice bar.
    assert!(!app.screen().matches("id:workspace-notice")?);

    // It clears itself (2.8 s for a positive toast).
    app.wait_for_gone("id:toast-banner", std::time::Duration::from_secs(6))?;
    Ok(())
}

#[test]
fn thread_stream_folds_thoughts_and_shows_quiet_tool_rows() -> Result<(), String> {
    let mut app = start_desktop();
    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;

    // P1-4: reasoning is folded behind one muted line by default.
    app.wait_for("id:thought-toggle-it_sched_1t")?;
    app.wait_for("id:thought-toggle-it_sched_1t >> text:思考过程")?;
    assert!(!app.screen().matches("id:thought-body-it_sched_1t")?);
    app.press("id:thought-toggle-it_sched_1t")?;
    app.wait_for("id:thought-body-it_sched_1t")?;

    // Tool calls are one quiet line; the payload unfolds under `详情`.
    let row = height_of(&app, "id:tool-row-it_sched_2")?;
    assert!(row > 0.0 && row < 40.0, "tool row height {row}");
    app.wait_for("text:/编辑 src\\/scheduler\\/overnight.rs · 已修改 2 个文件/")?;

    // Centered composer capsule with a short placeholder.
    let capsule = app
        .screen()
        .layout("id:composer-capsule")?
        .ok_or("capsule")?
        .bounds;
    assert!(
        capsule.size.width.0 <= 800.5,
        "capsule {}",
        capsule.size.width.0
    );
    Ok(())
}

#[test]
fn main_chat_has_inspector_toggle_and_localized_ai_review() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:nav-main-chat")?;
    app.press("id:main-chat-inspector-toggle")?;
    app.wait_for("id:right-inspector")?;
    assert!(app.screen().selected("id:main-chat-inspector-toggle")?);
    app.press("id:main-chat-inspector-toggle")?;
    assert!(!app.screen().matches("id:right-inspector")?);

    // P1-1: AI revise completes cleanly in Chinese without coarse paragraph diff blocks.
    app.press("id:nav-today")?;
    app.press("id:today-action-approval-ap_send_vendor")?;
    app.press("id:outbox-ai-chip-short")?;
    app.wait_for("v2")?;
    assert!(!app.screen().matches("id:outbox-ai-diff")?);
    assert!(!app.screen().texts().iter().any(|t| t.contains("Accept")));
    Ok(())
}

#[test]
fn event_correction_requires_confirmation_and_can_be_cancelled() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:misc-event-ev_misc_badge_renewal")?;
    app.press("id:inspector-event-assign-menu")?;
    app.press("role:option[港口排班助手]")?;
    app.wait_for("已归入「港口排班助手」")?;
    for action in ["cancel", "confirm"] {
        app.press("id:inspector-event-reassign-menu")?;
        app.press("role:option[巡检文档库]")?;
        app.wait_for("仅将这条消息移至「巡检文档库」，保留原文和出处。")?;
        app.press(&format!("id:inspector-event-{action}-move"))?;
    }
    app.wait_for("已更正归入「巡检文档库」")?;
    Ok(())
}

#[test]
fn narrow_event_keeps_assignment_and_close_accessible() -> Result<(), String> {
    let mut app = start_desktop();
    app.set_viewport(Size::new(Points(900.0), Points(760.0)))?;
    app.press("id:misc-event-ev_misc_supplier_call")?;
    app.wait_for("id:inspector-event-assignment")?;
    assert!(!app.screen().matches("id:inspector-width-half")?);
    app.press("id:inspector-event-assign-menu")?;
    app.press("role:option[港口排班助手]")?;
    app.wait_for("已归入「港口排班助手」")?;
    app.press("id:inspector-close-btn")?;
    app.wait_for("id:today-scroll")?;
    Ok(())
}

#[test]
fn event_inspector_assigns_only_after_commit_and_follows_up_unassigned() -> Result<(), String> {
    let mut app = start_desktop();

    // P1-6: with the `活页` open, the board drops its status line column.
    app.press("id:board-tab-all")?;
    app.wait_for("id:today-status-line-proj-harbor-roster")?;
    app.press("id:misc-event-ev_misc_supplier_call")?;
    app.wait_for("id:inspector-event")?;
    assert!(
        !app.screen()
            .matches("id:today-status-line-proj-harbor-roster")?
    );

    // P1-5: unassigned events can be followed up; the footer is drawn because it has an action.
    app.wait_for("id:inspector-event-footer")?;
    app.wait_for("就此开线程跟进")?;

    // P0-2: compact assign dropdown + dismiss button disappear once the hub committed the assignment.
    app.press("id:inspector-event-assign-menu")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[港口排班助手]")?;
    app.wait_for("已归入「港口排班助手」")?;
    app.wait_for_gone(
        "id:inspector-event-assign-menu",
        std::time::Duration::from_secs(5),
    )?;
    app.wait_for_gone(
        "id:inspector-event-dismiss",
        std::time::Duration::from_secs(5),
    )?;
    app.wait_for("开线程跟进")?;
    app.press("id:inspector-close-btn")?;

    // `就此开线程跟进` on an unassigned event seeds the `主对话` draft.
    app.press("id:misc-event-ev_misc_badge_renewal")?;
    app.press("id:inspector-event-follow-up")?;
    app.wait_for("id:composer-input")?;
    let draft = app
        .screen()
        .input_text("id:composer-input")?
        .unwrap_or_default()
        .to_owned();
    assert!(draft.contains("门禁卡"), "draft: {draft}");
    Ok(())
}

/// Whether a `focus()` reached the view `selector` names since the last `clear_commands`.
fn focus_sent(app: &TestDesktop, selector: &str) -> Result<bool, String> {
    let id = app.screen().id(selector)?;
    Ok(app
        .screen()
        .commands()
        .iter()
        .any(|(node, cmd)| *node == id && matches!(cmd, Command::Focus)))
}

/// The offset the last scroll command sent to `selector` went to, since the last `clear_commands`
/// (the core resolves `scroll_to_end` into a `ScrollTo` once the content is laid out).
fn last_scroll_y(app: &TestDesktop, selector: &str) -> Result<Option<f32>, String> {
    let id = app.screen().id(selector)?;
    Ok(app
        .screen()
        .commands()
        .iter()
        .rev()
        .find_map(|(node, cmd)| match cmd {
            Command::ScrollTo { y, .. } if *node == id => Some(y.0),
            _ => None,
        }))
}

// ============================================================================
// v8 interaction overhaul (PR 18)
// ============================================================================

#[test]
fn conversation_opens_at_the_latest_message_and_offers_jump_back() -> Result<(), String> {
    let mut app = start_desktop();
    // A short window, so a thread's stream overflows and "the end" is below the top.
    app.set_viewport(nsh_engine::Size::new(Points(1360.0), Points(400.0)))?;

    // Opening `主对话` scrolls to its end (its few messages may all fit).
    app.clear_commands();
    app.press("id:nav-main-chat")?;
    app.wait_for("id:conversation-scroll")?;
    assert!(last_scroll_y(&app, "id:conversation-scroll")?.is_some());

    // A thread opens at its latest message, not at the oldest.
    app.clear_commands();
    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    let end = last_scroll_y(&app, "id:conversation-scroll")?.ok_or("no scroll on open")?;
    assert!(
        end > 96.0,
        "thread opened at y={end}, not at the latest message"
    );
    assert!(!app.screen().matches("id:jump-to-latest-btn")?);

    // Scrolled up, the quiet `回到最新` pill shows and brings the stream back.
    app.scroll("id:conversation-scroll", Points(-end))?;
    app.wait_for("id:jump-to-latest-btn")?;
    app.clear_commands();
    app.press("id:jump-to-latest-btn")?;
    let y = last_scroll_y(&app, "id:conversation-scroll")?.ok_or("no scroll on jump")?;
    assert!(y > 96.0, "jumped to y={y}");
    app.wait_for_gone("id:jump-to-latest-btn", std::time::Duration::from_secs(5))?;

    // Sending follows the new message down.
    app.clear_commands();
    app.type_text("id:composer-input", "补一条跨月夜班用例")?;
    app.submit("id:composer-input")?;
    app.wait_for("text:/已收到：「补一条跨月夜班用例」/")?;
    let y = last_scroll_y(&app, "id:conversation-scroll")?.ok_or("no scroll on send")?;
    assert!(y >= end, "after send y={y} < {end}");
    Ok(())
}

#[test]
fn today_starts_at_the_top_with_board_head_blockers_and_day_hints() -> Result<(), String> {
    let mut app = start_desktop();

    // Entering `今日` scrolls to the hero, every time.
    app.press("id:nav-main-chat")?;
    app.clear_commands();
    app.press("id:nav-today")?;
    app.wait_for("id:today-scroll")?;
    assert_eq!(last_scroll_y(&app, "id:today-scroll")?, Some(0.0));

    // Board column header, the `卡点` column, and per-day hints on the 7-day strip.
    app.wait_for("id:today-pulse-scope")?;
    app.wait_for("text:演示数据 · 尚未连接主端")?;
    assert!(!app.screen().matches("id:today-executive-pulse")?);
    app.wait_for("id:today-board-head")?;
    app.wait_for("id:today-board-head >> text:项目 · 分组")?;
    app.wait_for("id:today-board-head-blocker")?;
    app.wait_for("id:today-board-head >> text:近 7 天")?;
    app.press("id:board-tab-all")?;
    app.wait_for("id:today-blocker-proj-harbor-roster >> text:排班接口字段变更待供应商确认")?;
    app.wait_for("id:today-project-proj-ops-handbook >> text:无卡点")?;
    app.wait_for("id:today-spark-proj-harbor-roster-day-6")?;
    for day in 0..7 {
        let sel = format!("id:today-spark-proj-harbor-roster-day-{day}");
        let a11y = app.screen().accessibility(Some(&sel))?.ok_or("day bar")?;
        let label = a11y.label.unwrap_or_default();
        assert!(
            label.contains(" · ") && (label.ends_with("条动态") || label.ends_with("无动静")),
            "day {day}: {label}"
        );
    }

    // A blocker opens its evidence in the `活页`, not the dossier.
    app.press("id:today-blocker-proj-harbor-roster")?;
    app.wait_for("id:inspector-event")?;
    assert!(!app.screen().matches("id:project-dossier")?);
    // The narrow board drops `现状` and `卡点`.
    assert!(!app.screen().matches("id:today-board-head-blocker")?);
    Ok(())
}

#[test]
fn dossier_project_switch_keeps_drafts_and_discards_the_other_definition_editor()
-> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:project-proj-harbor-roster")?;
    app.press("id:dossier-intent-note")?;
    app.type_text("id:dossier-composer-input", "排班备注")?;
    app.press("id:dossier-def-edit-btn")?;
    app.type_text("id:dossier-def-editor", "排班定义")?;
    app.press("id:project-proj-ops-handbook")?;
    assert!(!app.screen().matches("id:dossier-def-editor")?);
    assert_eq!(
        app.screen().input_text("id:dossier-composer-input")?,
        Some("")
    );
    app.wait_for("text:问进展，或派活开一条新线程…")?;
    app.type_text("id:dossier-composer-input", "巡检任务")?;
    app.press("id:project-proj-harbor-roster")?;
    assert_eq!(
        app.screen().input_text("id:dossier-composer-input")?,
        Some("排班备注")
    );
    app.press("id:project-proj-ops-handbook")?;
    assert_eq!(
        app.screen().input_text("id:dossier-composer-input")?,
        Some("巡检任务")
    );
    Ok(())
}

#[test]
fn dossier_quick_sync_multiline_composer_and_definition_focus() -> Result<(), String> {
    let mut app = start_desktop();

    // With drafts pending there is no quick-sync strip; a calm project gets one.
    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("id:dossier-pending-outbox")?;
    assert!(!app.screen().matches("id:dossier-quick-sync")?);
    app.press("id:project-proj-ops-handbook")?;
    app.wait_for("id:dossier-quick-sync >> text:起草「巡检文档库」今日进展同步")?;
    app.wait_for("一键动作 · 入待批")?;

    // The composer is a multiline glass composer whose hint follows the intent.
    app.wait_for("text:问进展，或派活开一条新线程…")?;
    app.press("id:dossier-intent-note")?;
    app.wait_for("text:记一笔今天的决定，会写进时间线…")?;
    app.press("id:dossier-intent-thread")?;
    app.type_text("id:dossier-composer-input", "第一行\n第二行")?;
    assert_eq!(
        app.screen().input_text("id:dossier-composer-input")?,
        Some("第一行\n第二行")
    );
    app.clear("id:dossier-composer-input")?;

    // `编辑` focuses the definition editor; Esc leaves without saving.
    app.press("id:dossier-def-edit-btn")?;
    app.wait_for("id:dossier-def-editor")?;
    app.type_text("id:dossier-def-editor", "不该保存的改动")?;
    app.press_key("Escape")?;
    app.wait_for_gone("id:dossier-def-editor", std::time::Duration::from_secs(5))?;
    assert!(!app.screen().shows("不该保存的改动"));

    // One click drafts the sync in a new thread (the draft then waits for approval).
    app.press("id:dossier-quick-sync")?;
    app.wait_for("id:thread-workbench")?;
    app.wait_for("text:/已收到：「起草「巡检文档库」今日进展同步/")?;
    Ok(())
}

#[test]
fn sidebar_row_opens_and_expands_and_plus_starts_a_thread_intent() -> Result<(), String> {
    let mut app = start_desktop();

    // A project row opens its dossier and shows its threads; the chevron alone folds them.
    assert!(!app.screen().matches("id:sidebar-thread-th_harbor_sched")?);
    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("id:project-dossier")?;
    app.wait_for("id:sidebar-thread-th_harbor_sched")?;
    app.press("id:project-expand-proj-harbor-roster")?;
    assert!(!app.screen().matches("id:sidebar-thread-th_harbor_sched")?);
    assert!(app.screen().matches("id:project-dossier")?);

    // `+` on another project: its dossier, `派活开线程`, composer focused.
    app.press("id:project-more-proj-ops-handbook")?;
    app.wait_for("text:新线程")?;
    app.clear_commands();
    app.press("id:project-more-new-thread")?;
    app.wait_for("id:dossier-quick-sync")?;
    assert!(app.screen().selected("id:dossier-intent-thread")?);
    assert!(focus_sent(&app, "id:dossier-composer-input")?);
    Ok(())
}

#[test]
fn pairing_and_seat_entries_consolidate_into_settings_and_return_to_previous_route()
-> Result<(), String> {
    let mut app = start_desktop();

    // Open a project dossier, then jump to Pairing from the sidebar: it routes straight into
    // canonical Settings → 配对与设备 without a duplicate modal overlay.
    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("id:project-dossier")?;
    app.press("id:nav-pairing")?;
    app.wait_for("id:settings-view")?;
    assert!(!app.screen().matches("id:seat-modal-overlay")?);
    assert!(app.screen().selected("id:settings-nav-pairing")?);
    app.wait_for("id:pair-invite-btn")?;

    // Switch through Seat and Rules inside the same canonical Settings shell.
    app.press("id:settings-nav-seat")?;
    assert!(app.screen().selected("id:settings-nav-seat")?);
    app.wait_for("text:/当前在首选机器（Mac）/")?;
    app.press("id:settings-nav-rules")?;
    assert!(app.screen().selected("id:settings-nav-rules")?);
    app.wait_for("id:settings-rules")?;
    app.wait_for("id:rule-role-main")?;

    // Esc closes Settings and restores the project dossier.
    app.press_key("Escape")?;
    assert!(!app.screen().matches("id:settings-view")?);
    app.wait_for("id:project-dossier")?;

    // `配对` opens Settings on Pairing again; the rail's back button returns to the dossier.
    app.press("id:nav-pairing")?;
    app.wait_for("id:settings-view")?;
    assert!(app.screen().selected("id:settings-nav-pairing")?);
    app.press("id:settings-back-btn")?;
    assert!(!app.screen().matches("id:settings-view")?);
    app.wait_for("id:project-dossier")?;
    Ok(())
}

#[test]
fn cmd_backslash_toggles_the_inspector_on_every_page() -> Result<(), String> {
    let mut app = start_desktop();

    // `今日`: the first item waiting on me.
    app.press_key("mod+\\")?;
    app.wait_for("id:right-inspector")?;
    app.press_key("mod+\\")?;
    assert!(!app.screen().matches("id:right-inspector")?);

    // A thread: `产物与文件`, pointing at its Diff when it changed files.
    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.press_key("mod+\\")?;
    app.wait_for("id:files-tab")?;
    app.press("id:files-open-diff-btn")?;
    app.wait_for("id:diff-inspector-title")?;
    app.press_key("mod+\\")?;
    assert!(!app.screen().matches("id:right-inspector")?);

    // A dossier: its first pending draft.
    app.press("id:thread-crumb-project")?;
    app.wait_for("id:project-dossier")?;
    app.press_key("mod+\\")?;
    app.wait_for("发件箱核对")?;
    Ok(())
}

// ============================================================================
// Live bugs 12-13: resizable panes, own messages, 产物与文件, model + thinking pickers
// ============================================================================

fn width_of(app: &TestDesktop, selector: &str) -> Result<f32, String> {
    Ok(app
        .screen()
        .layout(selector)?
        .ok_or_else(|| format!("{selector} not laid out"))?
        .bounds
        .size
        .width
        .0)
}

fn drag_x(app: &mut TestDesktop, selector: &str, dx: f32) -> Result<(), String> {
    app.drag(
        selector,
        nsh_core::geometry::point(Points(dx), Points(0.0)),
        nsh_testing::DragOptions::default(),
    )
}

#[test]
fn sidebar_and_inspector_dividers_resize_panes_and_presets_snap() -> Result<(), String> {
    let mut app = start_desktop();
    let sidebar = "id:sidebar-pane";
    let near = |a: f32, b: f32| (a - b).abs() < 3.0;

    // Sidebar: 276 by default, follows the drag, clamped to 200 … 440.
    let w0 = width_of(&app, sidebar)?;
    assert!(near(w0, 276.0), "default sidebar width {w0}");
    drag_x(&mut app, "label:拖动调整侧边栏宽度", 80.0)?;
    let w1 = width_of(&app, sidebar)?;
    assert!(near(w1, 356.0), "dragged sidebar width {w1}");
    drag_x(&mut app, "label:拖动调整侧边栏宽度", -400.0)?;
    assert!(near(width_of(&app, sidebar)?, 200.0));
    drag_x(&mut app, "label:拖动调整侧边栏宽度", 600.0)?;
    assert!(near(width_of(&app, sidebar)?, 440.0));

    // Collapse to the rail and back (at the last width).
    app.press("id:sidebar-collapse-btn")?;
    app.wait_for("id:sidebar-rail")?;
    assert!(!app.screen().matches(sidebar)?);
    app.press("id:sidebar-expand-btn")?;
    app.wait_for(sidebar)?;
    assert!(near(width_of(&app, sidebar)?, 440.0));

    // `活页`: dragging its divider left widens it; neither preset shows selected; presets snap.
    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.press("id:thread-inspector-toggle")?;
    app.wait_for("id:right-inspector")?;
    let i0 = width_of(&app, "id:right-inspector")?;
    drag_x(&mut app, "label:拖动调整活页宽度", -60.0)?;
    let i1 = width_of(&app, "id:right-inspector")?;
    assert!(near(i1, i0 + 60.0), "dragged 活页 {i0} → {i1}");
    assert!(!app.screen().selected("id:inspector-width-half")?);
    assert!(!app.screen().selected("id:inspector-width-wide")?);
    drag_x(&mut app, "label:拖动调整活页宽度", 2000.0)?;
    assert!(near(width_of(&app, "id:right-inspector")?, 320.0));
    drag_x(&mut app, "label:拖动调整侧边栏宽度", -190.0)?;
    drag_x(&mut app, "label:拖动调整活页宽度", -2000.0)?;
    drag_x(&mut app, "label:拖动调整侧边栏宽度", 190.0)?;
    assert!(near(
        width_of(&app, "id:right-inspector")?,
        width_of(&app, "id:main-stage")? * 0.78
    ));
    app.press("id:inspector-width-wide")?;
    assert!(app.screen().selected("id:inspector-width-wide")?);
    let stage = width_of(&app, "id:main-stage")?;
    let wide = width_of(&app, "id:right-inspector")? / stage;
    assert!((wide - 0.70).abs() < 0.02, "⅔ snap ratio {wide}");
    Ok(())
}

/// Test ids of the owner's message bubbles holding `text`.
fn user_bubbles_with(app: &TestDesktop, text: &str) -> Result<Vec<String>, String> {
    let screen = app.screen();
    let ids: Vec<String> = screen
        .layout_nodes()
        .into_iter()
        .filter_map(|n| n.test_id.map(|t| t.to_string()))
        .filter(|t| t.starts_with("user-msg-"))
        .collect();
    let mut out = Vec::new();
    for id in ids {
        if screen.matches(&format!("id:{id} >> text:{text}"))? {
            out.push(id);
        }
    }
    Ok(out)
}

#[test]
fn my_message_shows_as_one_right_aligned_bubble_right_after_send() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:nav-main-chat")?;
    let msg = "在这里面对话要看得到我说了啥";
    app.type_text("id:composer-input", msg)?;
    app.submit("id:composer-input")?;
    app.wait_for(&format!("text:{msg}"))?;
    let bubbles = user_bubbles_with(&app, msg)?;
    assert_eq!(bubbles.len(), 1, "exactly one bubble: {bubbles:?}");
    assert!(bubbles[0].starts_with("user-msg-in:"), "{bubbles:?}");

    // Right-aligned: the bubble ends at the stream's right edge, well past its middle.
    let screen = app.screen();
    let bubble = screen
        .layout(&format!("id:{}", bubbles[0]))?
        .ok_or("bubble laid out")?
        .bounds;
    let stream = screen
        .layout("id:conversation-scroll")?
        .ok_or("stream laid out")?
        .bounds;
    let stream_mid = stream.origin.x.0 + stream.size.width.0 / 2.0;
    assert!(
        bubble.origin.x.0 > stream_mid - bubble.size.width.0,
        "bubble starts right of centre-ish: {bubble:?} in {stream:?}"
    );
    Ok(())
}

#[test]
fn files_tab_lists_thread_artifacts_browses_and_previews_by_kind() -> Result<(), String> {
    let dir = tempfile::TempDir::new().expect("temp project dir");
    let root = dir.path();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::create_dir(root.join("node_modules")).unwrap();
    std::fs::write(
        root.join("report.html"),
        "<!doctype html><html><body><h1>港口排班审计</h1></body></html>",
    )
    .unwrap();
    std::fs::write(root.join("notes.md"), "# 交接说明\n\n- 夜班口径已确认").unwrap();
    std::fs::write(root.join("main.rs"), "fn main() { println!(\"排班\"); }").unwrap();
    std::fs::write(root.join("sub/deep.txt"), "子目录文件").unwrap();

    let mut app = start_desktop();
    app.press("id:nav-main-chat")?;
    // The `活页` opens on `产物与文件` by default.
    app.press("id:main-chat-inspector-toggle")?;
    app.wait_for("id:files-tab")?;
    assert!(app.screen().selected("id:inspector-tab-files")?);

    // A message naming files: code files are hidden by default while deliverables show up.
    let report = root.join("report.html");
    let notes = root.join("notes.md");
    let main_rs = root.join("main.rs");
    app.type_text(
        "id:composer-input",
        &format!(
            "报告在 `{}`，说明见 {}，源码 {}",
            report.display(),
            notes.display(),
            main_rs.display()
        ),
    )?;
    app.submit("id:composer-input")?;
    app.wait_for("id:files-lane-artifacts")?;
    app.wait_for("id:files-artifact-0 >> text:report.html")?;
    app.wait_for("id:files-artifact-1 >> text:notes.md")?;
    assert!(!app.screen().matches("id:files-artifact-2")?);
    app.wait_for("id:files-code-filter-bar")?;
    app.wait_for("id:files-toggle-code-btn >> text:显示代码")?;

    // Toggling `显示代码` reveals code files in thread artifacts, then hides them again.
    app.press("id:files-toggle-code-btn")?;
    app.wait_for("id:files-artifact-2 >> text:main.rs")?;
    app.wait_for("id:files-toggle-code-btn >> text:隐藏代码")?;
    app.press("id:files-toggle-code-btn")?;
    assert!(!app.screen().matches("id:files-artifact-2")?);

    // HTML: live WebView with viewport presets.
    app.press("id:files-artifact-0")?;
    app.wait_for("id:file-preview")?;
    app.wait_for("id:file-preview-name")?;
    assert!(app.screen().shows("report.html"));
    app.wait_for("id:inspector-html-webview")?;
    app.press("id:file-html-viewport-mobile")?;
    assert!(app.screen().selected("id:file-html-viewport-mobile")?);
    let w = width_of(&app, "id:inspector-html-webview")?;
    assert!((w - 390.0).abs() < 2.0, "390px viewport, got {w}");
    app.press("id:file-preview-reveal")?;
    app.wait_for("text:/已在文件管理器中显示/")?;
    app.press("id:file-preview-back")?;

    // Markdown renders.
    app.press("id:files-artifact-1")?;
    app.wait_for("id:file-preview-markdown")?;
    app.wait_for("text:/夜班口径已确认/")?;
    app.press("id:file-preview-back")?;

    // Browse the folder holding the artifact: dirs first, noisy dirs and code files skipped by default.
    app.press("id:files-artifact-dir-0")?;
    app.wait_for("id:files-entry-0 >> text:sub")?;
    assert!(!app.screen().shows("node_modules"));
    assert!(
        !app.screen().shows("main.rs"),
        "code file hidden in directory listing by default"
    );
    assert!(!app.screen().enabled("id:files-up-btn")?, "at the root");

    // Into a sub-directory and back up, never above the root.
    app.press("id:files-entry-0")?;
    app.wait_for("id:files-entry-0 >> text:deep.txt")?;
    app.wait_for("id:files-crumb-1")?;
    assert!(app.screen().shows("sub"));
    app.press("id:files-up-btn")?;
    app.wait_for("id:files-entry-0 >> text:sub")?;
    assert!(!app.screen().enabled("id:files-up-btn")?);

    // Name filter, then a code preview that copies its text.
    app.type_text("id:files-filter-input", "main")?;
    app.wait_for("id:files-entry-0 >> text:main.rs")?;
    assert!(!app.screen().matches("id:files-entry-1")?);
    app.press("id:files-entry-0")?;
    app.wait_for("id:file-preview-code")?;
    app.wait_for("text:/println!/")?;
    app.press("id:file-preview-copy")?;
    assert_eq!(
        app.screen().clipboard(),
        Some("fn main() { println!(\"排班\"); }")
    );
    app.press("id:file-preview-back")?;
    app.wait_for("id:files-entry-0 >> text:main.rs")?;
    Ok(())
}

#[test]
fn dossier_header_has_a_files_toggle() -> Result<(), String> {
    let mut app = start_desktop();
    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.press("id:thread-crumb-project")?;
    app.wait_for("id:project-dossier")?;
    app.press("id:dossier-inspector-toggle")?;
    app.wait_for("id:files-tab")?;
    // The demo project's directory is on another machine: said so, not listed.
    app.wait_for("id:files-remote-note")?;
    app.press("id:dossier-inspector-toggle")?;
    assert!(!app.screen().matches("id:right-inspector")?);
    Ok(())
}

#[test]
fn model_and_thinking_dropdowns_save_the_threads_agent_spec() -> Result<(), String> {
    let mut app = start_desktop();
    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.wait_for("id:composer-thinking-select >> text:思考 · 默认")?;

    // A Claude Code model, then its strongest thinking level.
    app.press("id:composer-agent-select")?;
    app.wait_for("role:listbox")?;
    app.wait_for("text:ACP 最近确认")?;
    app.wait_for("text:暂无回报")?;
    app.wait_for("text:下次请求")?;
    app.wait_for("text:Antigravity (agy) · 未验证候选")?;
    app.wait_for("text:Claude Code (claude-agent-acp) · 未验证候选")?;
    app.press("role:option[Claude Haiku 5.5 · 未验证]")?;
    app.wait_for("id:composer-agent-select >> text:Claude Haiku 5.5 · 未验证")?;
    app.press("id:composer-thinking-select")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[思考 · 极限]")?;
    app.wait_for("id:composer-thinking-select >> text:思考 · 极限")?;
    app.wait_for("text:/claude-agent-acp · claude-haiku-5-5 · 思考极限/")?;

    // agy has no `极限`: switching to Gemini drops it back to the default, and its list lacks it.
    app.press("id:composer-agent-select")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[Gemini 4 Neon · 未验证]")?;
    app.wait_for("id:composer-agent-select >> text:Gemini 4 Neon · 未验证")?;
    app.wait_for("id:composer-thinking-select >> text:思考 · 默认")?;
    app.press("id:composer-thinking-select")?;
    app.wait_for("role:listbox")?;
    assert!(!app.screen().matches("role:option[思考 · 极限]")?);
    app.press("role:option[思考 · 超高]")?;
    app.wait_for("id:composer-thinking-select >> text:思考 · 超高")?;
    Ok(())
}

// ---------------------------------------------------------------- Wave 5 daily-driver workbench

/// The first on-screen test id starting with `prefix` (ids carrying hub-made item ids).
fn find_test_id(app: &TestDesktop, prefix: &str) -> Option<String> {
    app.screen()
        .layout_nodes()
        .into_iter()
        .filter_map(|n| n.test_id.map(|t| t.to_string()))
        .find(|t| t.starts_with(prefix))
}

#[test]
fn slash_popover_filters_navigates_ime_safely_and_runs_session_controls() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:nav-main-chat")?;
    app.type_text("id:composer-input", "/")?;
    app.wait_for("id:slash-popover")?;
    app.wait_for("id:slash-popover >> text:会话控制")?;
    app.wait_for("id:slash-popover >> text:我的技能")?;
    app.wait_for("id:slash-item-weekly-report")?;
    // A floating list with a real height (never collapsed to 0pt).
    assert!(height_of(&app, "id:slash-popover")? > 120.0);
    assert!(height_of(&app, "id:slash-popover-scroll")? > 100.0);
    assert!(height_of(&app, "id:slash-item-compact")? > 20.0);

    assert!(app.screen().selected("id:slash-item-compact")?);
    app.press_key("down")?;
    assert!(app.screen().selected("id:slash-item-handoff")?);
    // Mid-IME the arrows belong to the IME.
    app.compose("id:composer-input", "zhou")?;
    app.press_key("down")?;
    assert!(app.screen().selected("id:slash-item-handoff")?);
    app.compose("id:composer-input", "")?;
    app.press_key("up")?;
    assert!(app.screen().selected("id:slash-item-compact")?);

    // Esc closes it for this draft; typing on reopens it, filtered.
    app.press_key("Escape")?;
    assert!(!app.screen().matches("id:slash-popover")?);
    app.type_text("id:composer-input", "wee")?;
    app.wait_for("id:slash-item-weekly-report")?;
    assert!(!app.screen().matches("id:slash-item-compact")?);
    // Enter takes the row: the skill goes into the draft, nothing is sent.
    app.submit("id:composer-input")?;
    assert_eq!(
        app.screen().input_text("id:composer-input")?,
        Some("/weekly-report ")
    );
    assert!(!app.screen().matches("id:slash-popover")?);

    // `/compact` runs and clears the draft.
    app.clear("id:composer-input")?;
    app.type_text("id:composer-input", "/comp")?;
    app.wait_for("id:slash-item-compact")?;
    app.submit("id:composer-input")?;
    assert_eq!(
        app.screen().input_text("id:composer-input")?,
        Some("/compact")
    );
    app.submit("id:composer-input")?;
    app.wait_for("已压缩上下文")?;
    assert_eq!(app.screen().input_text("id:composer-input")?, Some(""));

    // The bar's `/` button opens the whole list; a click inserts the skill.
    app.press("id:composer-skills-btn")?;
    app.wait_for("id:slash-popover")?;
    app.press("id:slash-item-weekly-report")?;
    assert_eq!(
        app.screen().input_text("id:composer-input")?,
        Some("/weekly-report ")
    );
    Ok(())
}

#[test]
fn slash_popover_lists_agent_commands_and_hands_off_to_a_clean_thread() -> Result<(), String> {
    let mut app = start_desktop();
    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.type_text("id:composer-input", "/")?;
    app.wait_for("id:slash-popover >> text:Agent 命令")?;
    app.wait_for("id:slash-item-review")?;
    app.wait_for("id:slash-item-init")?;
    app.wait_for("id:slash-item-roster-audit >> text:项目")?;
    // The agent's own `compact` folds into the built-in.
    assert_eq!(app.screen().count("id:slash-item-compact")?, 1);

    app.clear("id:composer-input")?;
    app.type_text("id:composer-input", "/handoff")?;
    app.submit("id:composer-input")?;
    app.wait_for("已交接到干净新线程")?;
    app.wait_for("id:thread-crumb-title")?;
    app.wait_for("text:修复夜班跨日排班冲突 · 交接")?;
    app.wait_for("text:/交接自「修复夜班跨日排班冲突」/")?;
    Ok(())
}

#[test]
fn context_meter_compacts_and_hands_off_from_the_composer_bar() -> Result<(), String> {
    let mut app = start_desktop();
    // Before the agent reports usage: a quiet `上下文`, still one click from compact / handoff.
    app.press("id:nav-main-chat")?;
    app.wait_for("id:composer-context-btn >> text:上下文")?;
    app.press("id:composer-context-btn")?;
    app.wait_for("id:context-popover")?;
    app.wait_for("text:/等待本轮模型上报用量/")?;
    app.wait_for("id:context-compact-btn")?;
    app.press_key("Escape")?;
    assert!(!app.screen().matches("id:context-popover")?);

    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.wait_for("id:composer-context-btn >> text:ctx 84%")?;
    app.press("id:composer-context-btn")?;
    app.wait_for("id:context-popover")?;
    assert!(height_of(&app, "id:context-popover")? > 40.0);
    app.wait_for("id:context-detail")?;
    app.wait_for("text:168k / 200k")?;
    app.press("id:context-compact-btn")?;
    app.wait_for("已压缩上下文")?;
    app.wait_for("id:composer-context-btn >> text:ctx 8%")?;
    assert!(!app.screen().matches("id:context-popover")?);

    app.press("id:composer-context-btn")?;
    app.press("id:context-handoff-btn")?;
    app.wait_for("已交接到干净新线程")?;
    app.wait_for("id:thread-crumb-title")?;
    app.wait_for("text:修复夜班跨日排班冲突 · 交接")?;
    Ok(())
}

#[test]
fn mention_popover_and_files_tab_add_removable_chips_sent_as_references() -> Result<(), String> {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let report = dir.path().join("report.html");
    std::fs::write(&report, "<!doctype html><p>夜班</p>").unwrap();

    let mut app = start_desktop();
    app.press("id:nav-main-chat")?;
    // `@` from the bar: the popover opens with a real height even before anything matches.
    app.press("id:composer-mention-btn")?;
    app.wait_for("id:mention-popover")?;
    assert_eq!(app.screen().input_text("id:composer-input")?, Some("@"));
    assert!(height_of(&app, "id:mention-popover-scroll")? > 20.0);
    // Two characters search the knowledge base.
    app.type_text("id:composer-input", "排班")?;
    app.wait_for("id:mention-popover >> text:知识库")?;
    app.wait_for("id:mention-item-0")?;
    assert!(height_of(&app, "id:mention-item-0")? > 20.0);
    app.submit("id:composer-input")?;
    app.wait_for("id:composer-mention-chip-0 >> text:/^KB · /")?;
    assert_eq!(app.screen().input_text("id:composer-input")?, Some(""));
    assert!(!app.screen().matches("id:mention-popover")?);
    app.press("id:composer-mention-remove-0")?;
    assert!(!app.screen().matches("id:composer-mention-chip-0")?);

    // An address is not a mention.
    app.type_text("id:composer-input", "mail ut@localhost")?;
    assert!(!app.screen().matches("id:mention-popover")?);
    app.clear("id:composer-input")?;

    // A message naming a file: the `活页` lists it, and its `@` puts it in the composer.
    app.type_text("id:composer-input", &format!("报告在 {}", report.display()))?;
    app.submit("id:composer-input")?;
    app.press("id:main-chat-inspector-toggle")?;
    app.wait_for("id:files-artifact-0 >> text:report.html")?;
    app.press("id:file-mention-artifact-0")?;
    app.wait_for("text:/已引用 @.*report\\.html/")?;
    app.wait_for("id:composer-mention-chip-0 >> text:/report\\.html$/")?;
    // The agent's echo names the file too: one click opens it in the `活页`.
    app.press("id:inspector-close-btn")?;
    let chip = find_test_id(&app, "msg-file-").ok_or("a file chip under the reply")?;
    app.press(&format!("id:{chip}"))?;
    app.wait_for("id:file-preview")?;
    app.wait_for("id:file-preview-name")?;
    assert!(app.screen().shows("report.html"));

    // Sending carries the reference ahead of the text and clears the chip.
    app.type_text("id:composer-input", "看看这份")?;
    app.submit("id:composer-input")?;
    app.wait_for("text:/^@.*report\\.html\\n\\n看看这份$/")?;
    assert!(!app.screen().matches("id:composer-mention-chip-0")?);
    Ok(())
}

#[test]
fn settings_skills_tab_lists_skills_and_mcp_and_inserts_into_the_composer() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:nav-main-chat")?;
    app.press("id:nav-pairing")?;
    app.wait_for("id:settings-view")?;
    app.press("id:settings-nav-skills")?;
    assert!(app.screen().selected("id:settings-nav-skills")?);
    app.wait_for("id:seat-modal-skills")?;
    app.wait_for("id:skills-modal-count >> text:3 个技能")?;
    app.wait_for("id:skill-row-roster-audit >> text:项目")?;
    app.wait_for("id:skill-row-weekly-report >> text:Claude")?;
    app.wait_for("id:mcp-row-untread >> text:已启用")?;
    app.wait_for("id:mcp-row-docs-search >> text:已停用")?;
    app.press("id:skills-modal-refresh")?;

    app.type_text("id:skills-modal-search", "周报")?;
    app.wait_for("id:skill-row-weekly-report")?;
    assert!(!app.screen().matches("id:skill-row-roster-audit")?);
    app.press("id:skill-copy-weekly-report")?;
    assert_eq!(
        app.screen().clipboard(),
        Some("/home/demo/.claude/skills/weekly-report")
    );
    app.press("id:skill-use-weekly-report")?;
    assert!(!app.screen().matches("id:settings-view")?);
    assert_eq!(
        app.screen().input_text("id:composer-input")?,
        Some("/weekly-report ")
    );
    Ok(())
}

#[test]
fn dossier_worktree_toggle_branch_picker_and_slash_feed_thread_create() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("id:project-dossier")?;
    app.wait_for("id:dossier-branch-select >> text:当前分支")?;
    assert!(!app.screen().selected("id:dossier-worktree-toggle")?);
    app.press("id:dossier-worktree-toggle")?;
    assert!(app.screen().selected("id:dossier-worktree-toggle")?);

    // `/` here offers skills, not the thread's session controls.
    app.press("id:composer-skills-btn")?;
    app.wait_for("id:slash-popover")?;
    assert!(height_of(&app, "id:slash-popover-scroll")? > 20.0);
    assert!(!app.screen().matches("id:slash-item-compact")?);
    app.press("id:slash-item-roster-audit")?;
    assert_eq!(
        app.screen().input_text("id:dossier-composer-input")?,
        Some("/roster-audit ")
    );
    app.type_text("id:dossier-composer-input", "核对本周排班")?;
    app.submit("id:dossier-composer-input")?;

    // `ThreadCreate { worktree: true }`: the new thread works in its own worktree.
    app.wait_for("id:thread-workbench")?;
    app.wait_for("id:thread-branch-chip >> text:⎇ 独立 worktree")?;
    app.wait_for("text:/已收到：「\\/roster-audit 核对本周排班」/")?;
    // The demo directory lives on another machine: no `目录 ▾` menu for it.
    assert!(!app.screen().matches("id:thread-workdir-menu")?);
    // The toggle was for that one thread.
    app.press("id:thread-crumb-project")?;
    app.wait_for("id:project-dossier")?;
    assert!(!app.screen().selected("id:dossier-worktree-toggle")?);
    Ok(())
}

#[test]
fn assistant_messages_and_code_blocks_copy_in_one_click() -> Result<(), String> {
    let mut app = start_desktop_with_demo_controls();
    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.press("id:stream-sim-btn")?;
    app.wait_for("text:/heal_tail/")?;

    let code = find_test_id(&app, "code-copy-").ok_or("a code block copy button")?;
    let item = code
        .strip_prefix("code-copy-")
        .and_then(|rest| rest.rsplit_once('-'))
        .map(|(item, _)| item.to_owned())
        .ok_or("item id in the code copy id")?;
    app.wait_for(&format!("id:code-block-{item}-1 >> text:rust"))?;
    app.press(&format!("id:{code}"))?;
    let copied = app.screen().clipboard().unwrap_or_default().to_owned();
    assert!(copied.starts_with("pub fn heal_tail"), "{copied}");
    assert!(!copied.contains("```"));
    app.wait_for("已复制代码")?;

    app.press(&format!("id:msg-copy-{item}"))?;
    let whole = app.screen().clipboard().unwrap_or_default().to_owned();
    assert!(
        whole.contains("```rust") && whole.contains("macOS 冷启"),
        "{whole}"
    );
    app.wait_for("已复制消息")?;
    Ok(())
}

#[test]
fn thread_archive_hides_from_sidebar_and_restores_from_dossier() -> Result<(), String> {
    let mut app = start_desktop();
    open_thread(&mut app, "th_harbor_sched", "修复夜班")?;
    app.wait_for("id:thread-archive-btn")?;

    // Archive: thread leaves sidebar, returns to project dossier, and appears under 已归档.
    app.press("id:thread-archive-btn")?;
    app.wait_for("id:project-dossier")?;
    app.wait_for("已归档线程")?;
    assert!(!app.screen().matches("id:sidebar-thread-th_harbor_sched")?);
    app.wait_for("id:dossier-archived-toggle")?;

    // Expand archived list and restore back to sidebar.
    app.press("id:dossier-archived-toggle")?;
    app.wait_for("id:dossier-unarchive-th_harbor_sched")?;
    app.press("id:dossier-unarchive-th_harbor_sched")?;
    app.wait_for("已恢复线程")?;
    app.wait_for("id:sidebar-thread-th_harbor_sched")?;
    assert!(!app.screen().matches("id:dossier-archived-toggle")?);
    Ok(())
}

#[test]
fn markdown_file_links_open_md_and_html_in_artifact_sidebar() -> Result<(), String> {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let md_path = dir.path().join("W50-draft.md");
    let html_path = dir.path().join("summary.html");
    std::fs::write(
        &md_path,
        "# W50 周报初稿\n\n点击 [摘要页](summary.html) 查看。",
    )
    .unwrap();
    std::fs::write(
        &html_path,
        "<!doctype html><html><body><h1>周报视图</h1></body></html>",
    )
    .unwrap();

    let mut app = start_desktop();
    app.press("id:nav-main-chat")?;
    app.type_text(
        "id:composer-input",
        &format!(
            "请审阅 [W50-draft.md](file://{}#L1-L2) 与 [summary.html](file://{})",
            md_path.display(),
            html_path.display()
        ),
    )?;
    app.submit("id:composer-input")?;

    // Wait for the assistant echo with rendered Markdown links and file chips.
    app.wait_for("text:W50-draft.md")?;
    let chip = find_test_id(&app, "msg-file-").ok_or("a file chip under the reply")?;
    app.wait_for(&format!("id:{chip} >> text:/^(MD|HTML) · /"))?;

    // Clicking the Markdown link directly opens Markdown preview in `活页 · 产物与文件`.
    app.press("W50-draft.md")?;
    app.wait_for("id:file-preview-markdown")?;
    app.wait_for("id:file-preview-name")?;
    assert!(app.screen().shows("W50 周报初稿"));

    // Clicking a relative HTML link inside the previewed Markdown opens the WebView preview!
    app.press("摘要页")?;
    app.wait_for("id:inspector-html-webview")?;
    app.wait_for("id:file-preview-name")?;
    assert!(app.screen().shows("summary.html"));
    assert!(height_of(&app, "id:inspector-html-webview")? >= 280.0);

    // Composer `产物` toggle closes and re-opens `活页 · 产物与文件`.
    app.press("id:toggle-files-panel-btn")?;
    assert!(!app.screen().matches("id:right-inspector")?);
    app.press("id:toggle-files-panel-btn")?;
    app.wait_for("id:files-tab")?;

    // When `活页` is displaying an Event / Outbox card, the header shortcut switches back to `产物与文件`.
    app.press("id:nav-today")?;
    app.wait_for("供应商来电：询问月底对账口径")?;
    app.press("供应商来电：询问月底对账口径")?;
    app.wait_for("id:inspector-switch-files-btn")?;
    app.press("id:inspector-switch-files-btn")?;
    app.wait_for("id:files-tab")?;
    Ok(())
}

#[test]
fn dossier_shows_status_snapshots_and_event_digest_in_inspector() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("id:dossier-verdict")?;
    app.wait_for("id:dossier-status-snapshots")?;
    app.wait_for("id:status-snapshot-snap_harbor_ops")?;
    app.wait_for("工程与现场现状 · 数据快照")?;
    app.wait_for("text:/现场 联调验收/")?;
    app.wait_for("id:status-snapshot-open-snap_harbor_ops")?;

    // Clicking a timeline event opens the inspector showing both filtered summary and excerpt.
    app.press("id:tl-event-ev_harbor_blk_vendor")?;
    app.wait_for("id:inspector-event-summary")?;
    app.wait_for("id:inspector-event-quote")?;
    app.wait_for("内容摘要")?;
    app.wait_for("正文摘录")?;
    app.wait_for("text:/下周三前给切换时间/")?;
    Ok(())
}

#[test]
fn project_dossier_displays_and_controls_long_running_automations() -> Result<(), String> {
    let mut app = start_desktop();

    // A project with automations shows `运行机制` and lets the owner run or pause/resume them.
    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("id:dossier-automations")?;
    app.wait_for("id:dossier-auto-pr-autopilot")?;
    app.wait_for("PR 自动巡检与合入")?;
    app.wait_for("每 5 分钟")?;
    app.wait_for("text:/正常（无待处理 PR）/")?;

    // Trigger immediately.
    app.press("id:auto-run-pr-autopilot")?;
    app.wait_for("已触发运行机制")?;
    app.wait_for("text:/手动触发完成/")?;

    // Pause -> badge shows `已暂停` and button flips to `恢复`.
    app.press("id:auto-toggle-pr-autopilot")?;
    app.wait_for("已暂停运行机制")?;
    app.wait_for("id:dossier-auto-pr-autopilot >> text:已暂停")?;
    app.wait_for("id:auto-toggle-pr-autopilot >> text:恢复")?;

    // Resume -> returns to active (`暂停`).
    app.press("id:auto-toggle-pr-autopilot")?;
    app.wait_for("已恢复运行机制")?;
    app.wait_for("id:auto-toggle-pr-autopilot >> text:暂停")?;

    // A project without automations does not show the section.
    app.press("id:project-proj-ops-handbook")?;
    app.wait_for("id:dossier-definition")?;
    assert!(!app.screen().matches("id:dossier-automations")?);
    Ok(())
}

#[test]
fn pending_outbox_can_be_deleted_from_today_dossier_and_inspector() -> Result<(), String> {
    let mut app = start_desktop();

    // 1. Delete a pending send directly from the `今日` queue without opening the inspector.
    assert!(
        !app.screen()
            .matches("id:today-discard-outbox-approval-ap_send_vendor")?
    );
    app.press("id:today-more-approval-ap_send_vendor")?;
    app.wait_for("id:today-discard-outbox-approval-ap_send_vendor")?;
    app.wait_for("id:nav-today-badge >> text:6")?;
    app.press("id:today-discard-outbox-approval-ap_send_vendor")?;
    app.wait_for("已删除待发消息")?;
    assert!(
        !app.screen()
            .matches("id:today-waiting-approval-ap_send_vendor")?
    );

    // 2. Open the project dossier and delete an awaiting_auth outbox row directly.
    app.press("id:project-proj-harbor-roster")?;
    app.press("id:dossier-more-ob_harbor_auth_3")?;
    app.wait_for("id:dossier-discard-outbox-ob_harbor_auth_3")?;
    app.press("id:dossier-discard-outbox-ob_harbor_auth_3")?;
    app.wait_for("已删除待发消息")?;
    assert!(!app.screen().matches("id:dossier-outbox-ob_harbor_auth_3")?);

    // 3. Open an `unknown` outbox row in the right-hand inspector and delete it via `删除待发`.
    app.press("id:dossier-outbox-ob_harbor_unknown_4")?;
    app.wait_for("id:inspector-outbox-reject-btn")?;
    app.press("id:inspector-outbox-reject-btn")?;
    app.wait_for("已删除待发消息")?;
    assert!(!app.screen().matches("id:right-inspector")?);
    assert!(
        !app.screen()
            .matches("id:dossier-outbox-ob_harbor_unknown_4")?
    );
    Ok(())
}

#[test]
fn android_os_launches_mobile_shell_and_opens_outbox_in_fullscreen_sheet() -> Result<(), String> {
    let _guard = STARTUP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ut_app::disable_os_browser_spawn_for_tests();
    let dir = tempfile::TempDir::new().expect("temp profile dir");
    let keystore = DeviceKeyStore::new_mock(KeystoreBackend::AndroidHardwareKeystore);
    let slot = Mutex::new(Some(ut_app::StartupBackend {
        profile_store: Some(PairedProfileStore::new(dir.path())),
        keystore,
    }));
    ut_app::set_startup_provider_for_tests(move || {
        slot.lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .expect("test startup provider must be consumed once")
    });
    let mut app = Headless::start(EngineConfig {
        viewport: Size::new(Points(390.0), Points(844.0)),
        environment: Environment {
            os: Os::Android,
            ..Environment::default()
        },
        ..EngineConfig::new(Root::of::<ut_app::App>())
    })
    .expect("android mobile headless start");

    // `App` automatically selects the mobile-first shell on `Os::Android` (no desktop sidebar).
    app.wait_for("id:mobile-shell")?;
    ut_app::clear_startup_provider_for_tests();
    app.wait_for("id:mobile-bottom-bar")?;
    assert!(!app.screen().matches("id:sidebar-pane")?);

    // Tap a pending outbox action on `今日` -> opens full-screen mobile `活页` sheet.
    app.wait_for("text:/排班助手项目群/")?;
    app.press("id:today-action-approval-ap_send_vendor")?;
    app.wait_for("id:mobile-inspector-overlay")?;
    app.wait_for("id:mobile-inspector-back-btn")?;
    app.press("id:mobile-inspector-back-btn")?;
    app.wait_for_gone(
        "id:mobile-inspector-overlay",
        std::time::Duration::from_secs(2),
    )?;

    // Switch to `连接` tab and confirm Android pairing/seat UI is accessible.
    app.press("id:mobile-tab-connect")?;
    app.wait_for("id:mobile-connect-view")?;
    app.wait_for("id:pairing-keystore-info")?;
    Ok(())
}

#[test]
fn create_project_modal_creates_project_in_selected_group_without_preexisting_dir()
-> Result<(), String> {
    let mut app = start_desktop();

    // 1. Open `新建项目` from the top `+` button, fill name + new group + summary (leaving dir empty).
    app.press("id:add-project-btn")?;
    app.wait_for("id:create-project-modal")?;
    app.type_text("id:create-project-name-input", "星象研习条线")?;
    app.press("id:create-project-group-select")?;
    app.wait_for("role:option[新建分组…]")?;
    app.press("role:option[新建分组…]")?;
    app.wait_for("id:create-project-new-group-input")?;
    app.type_text("id:create-project-new-group-input", "自研条线")?;
    app.type_text(
        "id:create-project-summary-input",
        "专注传统术数工具与产品探索",
    )?;
    app.press("id:create-project-submit-btn")?;

    // Modal closes, new group and project appear in sidebar, and the new dossier opens with summary.
    app.wait_for("id:group-toggle-自研条线")?;
    assert!(!app.screen().matches("id:create-project-modal")?);
    app.wait_for("id:project-dossier")?;
    app.wait_for("星象研习条线")?;
    app.wait_for("专注传统术数工具与产品探索")?;

    // 2. Group header `+` button pre-fills that exact group in the modal.
    app.press("id:group-add-project-自研条线")?;
    app.wait_for("id:create-project-modal")?;
    app.wait_for("id:create-project-group-select >> text:自研条线")?;
    app.type_text("id:create-project-name-input", "六爻工具线")?;
    app.press("id:create-project-submit-btn")?;
    assert!(!app.screen().matches("id:create-project-modal")?);
    app.wait_for("六爻工具线")?;
    Ok(())
}

#[test]
fn thread_hides_code_file_chips_and_opens_pasted_html_site_in_inspector() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let rs_path = dir.path().join("mod.rs");
    let html_path = dir.path().join("index.html");
    std::fs::write(&rs_path, "pub fn demo() {}").map_err(|e| e.to_string())?;
    std::fs::write(dir.path().join("styles.css"), "body { color: #111; }")
        .map_err(|e| e.to_string())?;
    std::fs::write(
        &html_path,
        "<!doctype html><html><head><link rel=\"stylesheet\" href=\"styles.css\"></head><body><h1>战略页</h1></body></html>",
    )
    .map_err(|e| e.to_string())?;

    let mut app = start_desktop();
    app.press("id:nav-main-chat")?;
    app.type_text(
        "id:composer-input",
        &format!(
            "代码在 {} ，页面在 file://{}",
            rs_path.display(),
            html_path.display()
        ),
    )?;
    app.submit("id:composer-input")?;

    // Only the non-code HTML artifact renders as a compact basename chip (`HTML · index.html`);
    // `.rs` code paths are suppressed from message chips and no unrelated `source-stack` appears.
    app.wait_for("text:HTML · index.html")?;
    assert!(!app.screen().shows("代码 · "));
    assert!(!app.screen().matches("id:source-stack")?);

    // Clicking the user's pasted `file://...index.html` chip opens it inside `活页` WebView.
    let user_chip = find_test_id(&app, "user-file-").ok_or("a compact file chip on user bubble")?;
    app.press(&format!("id:{user_chip}"))?;
    app.wait_for("id:inspector-html-webview")?;
    app.wait_for("id:file-preview-name")?;
    assert!(app.screen().shows("index.html"));
    Ok(())
}
