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

#[test]
fn main_chat_renders_and_submits_message_via_fake_hub() -> Result<(), String> {
    let mut app = start_desktop();

    // Direction A v8 lands on `今日` (pure decision board, no bottom chat composer).
    app.wait_for("text:/5 件事等你定夺/")?;
    assert!(!app.screen().matches("id:composer-input")?);

    // Switch to independent `主对话` route.
    app.press("id:nav-main-chat")?;
    app.wait_for("text:/当前共 5 项等你/")?;
    app.wait_for("id:source-stack")?;
    app.wait_for("text:/4 个来源 · KB / 消息 / 文件/")?;
    app.press("id:source-stack-toggle")?;
    app.wait_for("id:source-filter-all")?;
    app.press("id:source-filter-messages")?;
    app.press("id:source-stack-toggle")?;
    assert!(!app.screen().matches("id:source-filter-all")?);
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

    // Open project "港口排班助手" -> defaults to single-column Narrative Dossier (`档案` / Status).
    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("现状判断")?;
    app.wait_for("text:/班次冲突检测补齐边界单测/")?;
    app.wait_for("text:/排班助手项目群/")?;

    // Trigger manual patrol directly from project header -> updates narrative markdown.
    app.press("id:patrol-now-btn")?;
    app.wait_for("text:/最新巡检（手动触发）/")?;

    // Switch to 线程 tab -> shows project threads.
    app.press("id:tab-threads")?;
    app.wait_for("修复夜班跨日排班冲突")?;

    // Switch to 发件箱 tab -> shows project drafts.
    app.press("id:tab-outbox")?;
    app.wait_for("text:/以我名义 · 邮件 → 供应商联系人/")?;

    // Switch to 动作 tab -> shows actions from ut-project.yaml.
    app.press("id:tab-actions")?;
    app.wait_for("跑测试")?;
    app.wait_for("同步文档站")?;
    app.wait_for("生成催办")?;

    // Switch directly to second project -> lands on its dossier, then check its thread tab.
    app.press("id:project-proj-ops-handbook")?;
    app.wait_for("text:/巡检索引已更新/")?;
    app.press("id:tab-threads")?;
    app.wait_for("核对发布说明清单")?;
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

    app.press("id:nav-main-chat")?;
    app.type_text("id:composer-input", "主对话未发送草稿")?;
    app.press("id:project-proj-harbor-roster")?;
    app.press("id:tab-threads")?;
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
    app.press("id:tab-threads")?;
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
fn parallel_multi_thread_tabs_switch_and_close_cleanly() -> Result<(), String> {
    let mut app = start_desktop();

    app.press("id:project-proj-harbor-roster")?;
    app.press("id:tab-threads")?;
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
    app.press("id:tab-threads")?;
    app.press("id:toggle-progress-btn")?;
    app.wait_for("id:right-inspector")?;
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
    // Default App hides demo simulation buttons and exposes both inspector preview + browser fallback.
    let mut normal = start_desktop();
    normal.press("id:project-proj-harbor-roster")?;
    normal.press("id:tab-threads")?;
    assert!(normal.screen().enabled("id:stream-sim-btn").is_err());
    normal.wait_for(
        "text:/在活页预览 \\/workspace\\/harbor-roster\\/reports\\/shift-audit\\.html/",
    )?;
    normal.press("id:open-html-browser-btn-0")?;
    // N10: nonexistent local HTML path is safely refused instead of invoking the OS opener.
    normal.wait_for("text:/本地 HTML 文件不存在：.*shift-audit.html/")?;

    // With explicit demo controls switch enabled, live Delta/Snapshot probe heals Markdown fences.
    let mut demo = start_desktop_with_demo_controls();
    demo.press("id:project-proj-harbor-roster")?;
    demo.press("id:tab-threads")?;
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

    app.press("id:project-proj-harbor-roster")?;
    app.press("id:tab-outbox")?;
    app.wait_for(&format!(
        "text:/以我名义 · 邮件 → 供应商联系人 · v1 · 锁 #{orig_hash_prefix}/"
    ))?;

    // Unsaved edit MUST disable Approve button (3A guard).
    app.type_text("id:outbox-edit-input-ob_harbor_vendor_2", "（改稿确认）")?;
    assert!(
        !app.screen()
            .enabled("id:outbox-approve-ob_harbor_vendor_2")?
    );

    // Save edit -> bumps draft_version to v2 and locks the new content_hash prefix.
    app.press("id:outbox-save-ob_harbor_vendor_2")?;
    app.wait_for(&format!(
        "text:/以我名义 · 邮件 → 供应商联系人 · v2 · 锁 #{expected_new_prefix}/"
    ))?;
    assert!(
        app.screen()
            .enabled("id:outbox-approve-ob_harbor_vendor_2")?
    );

    app.press("id:outbox-preflight-ob_harbor_vendor_2")?;
    app.wait_for("text:/target_resolved：通过/")?;
    app.wait_for("text:/identity_ready：通过/")?;

    app.press("id:outbox-approve-ob_harbor_vendor_2")?;
    app.press("id:nav-today")?;
    app.wait_for("text:/4 件事等你定夺/")?;
    Ok(())
}

#[test]
fn outbox_awaiting_auth_and_unknown_follow_outbox_retryable_policy() -> Result<(), String> {
    let mut app = start_desktop();

    app.press("id:project-proj-harbor-roster")?;
    app.press("id:tab-outbox")?;

    // `Unknown` card explicitly warns "可能已发出" and permits manual retry per `policy::outbox_retryable`.
    app.wait_for("text:/可能已发出/")?;
    assert!(
        app.screen()
            .enabled("id:outbox-retry-ob_harbor_unknown_4")?
    );
    app.press("id:outbox-retry-ob_harbor_unknown_4")?;
    app.wait_for("text:/已批待发/")?;

    // `AwaitingAuth` allows retry and clears waiting item once queued for resend.
    assert!(app.screen().enabled("id:outbox-retry-ob_harbor_auth_3")?);
    app.press("id:outbox-retry-ob_harbor_auth_3")?;
    app.press("id:nav-today")?;
    app.wait_for("text:/4 件事等你定夺/")?;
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
    normal.wait_for("等你 4")?;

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
    app.wait_for("等你 4")?;

    // Filter to Ask card and submit reply.
    app.press("id:waiting-filter-asks")?;
    app.wait_for("text:/夜班跨日津贴按起算日还是结束日归属/")?;
    app.type_text("id:appr-reply-input", "按起算日归属")?;
    app.press("id:appr-reply-btn")?;
    app.wait_for("等你 3")?;

    // Filter to Review verdict card and acknowledge.
    app.press("id:waiting-filter-reviews")?;
    app.wait_for("text:/src\\/vendor.rs:48/")?;
    app.press("id:appr-ack-btn")?;
    app.wait_for("等你 2")?;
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
    app.wait_for("text:/G5 防脑裂：绝不静默改连别的主/")?;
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

    // 1. Starts on `今日` without a bottom chat composer and shows all 5 pending items
    //    with synced running / pending-review counts matching the sidebar quick-jump button.
    app.wait_for("text:/5 件事等你定夺 · 2 个项目 · 0 条运行中 · 1 条待复核/")?;
    app.wait_for("● 待复核 1")?;
    assert!(!app.screen().matches("id:composer-input")?);

    // Switch cross-project board tabs (`需关注` -> `全部项目` -> `按分组`).
    app.press("id:board-tab-all")?;
    app.wait_for("id:today-project-proj-ops-handbook")?;
    app.press("id:board-tab-grouped")?;
    app.wait_for("id:today-project-proj-harbor-roster")?;
    app.press("id:board-tab-attention")?;

    // 2. Click `核对并发出 →` on the owner-identity vendor email -> opens right `活页` without leaving `今日`.
    app.press("id:today-action-approval-ap_send_vendor")?;
    app.wait_for("id:right-inspector")?;
    app.wait_for("发件箱核对")?;
    app.wait_for("以我名义发出")?;
    app.wait_for("v1")?;
    // Still on `今日`!
    app.wait_for("text:/5 件事等你定夺/")?;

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

    // 4. Inline AI draft revision via quick chip (`更简短`) bumps draft_version to v3 and refreshes hash.
    app.press("id:outbox-ai-chip-short")?;
    app.wait_for("v3")?;
    app.wait_for("id:toast-banner")?;
    app.wait_for("id:outbox-ai-diff")?;
    app.wait_for("text:/剩余 1 处修改/")?;
    app.press("id:outbox-ai-accept-all")?;
    app.wait_for("text:/剩余 0 处修改/")?;
    app.press("id:outbox-ai-save-reviewed")?;

    // 5. One-click send performs dry-run preflight + hash-lock verification + approve/send cleanly.
    app.press("id:outbox-one-click-send")?;
    app.wait_for("text:/4 件事等你定夺/")?;

    // 6. Clicking an Ask item opens Approval inspector right on `今日`, allowing direct reply.
    app.press("id:today-action-approval-ap_ask_shift")?;
    app.wait_for("text:/夜班跨日津贴按起算日还是结束日归属/")?;
    app.type_text("id:appr-reply-input", "按起算日归属")?;
    app.press("id:appr-reply-btn")?;
    app.wait_for("text:/3 件事等你定夺/")?;

    // Close inspector cleanly.
    app.press("id:inspector-close-btn")?;
    assert!(!app.screen().matches("id:right-inspector")?);
    Ok(())
}

#[test]
fn sidebar_group_collapse_filter_active_only_and_running_popover_work() -> Result<(), String> {
    let mut app = start_desktop();

    // 1. Assign a custom group (`核心工程`) to `港口排班助手` so sidebar shows 2 distinct groups.
    app.press("id:project-proj-harbor-roster")?;
    app.press("id:project-group-toggle-btn")?;
    app.type_text("id:project-group-input", "核心工程")?;
    app.press("id:project-group-save-btn")?;
    app.wait_for("id:group-toggle-核心工程")?;
    app.wait_for("id:group-toggle-未分组")?;

    // 2. Collapse group `核心工程` -> hides `港口排班助手`; expand again -> visible.
    app.press("id:group-toggle-核心工程")?;
    assert!(!app.screen().matches("id:project-proj-harbor-roster")?);
    app.press("id:group-toggle-核心工程")?;
    app.wait_for("id:project-proj-harbor-roster")?;

    // 3. Expand project tree independently -> lists threads directly under the project,
    //    and exceeding 4 threads folds cleanly behind `全部 N 条线程`.
    app.press("id:project-expand-proj-harbor-roster")?;
    app.wait_for("id:sidebar-thread-th_harbor_sched")?;
    app.wait_for("id:sidebar-thread-th_harbor_api")?;
    for _ in 0..3 {
        app.press("id:new-thread-btn")?;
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

    // 6. Running/review quick-jump popover distinguishes running vs review counts and jumps cleanly.
    app.wait_for("● 待复核 1")?;
    app.press("id:running-popover-btn")?;
    app.wait_for("id:running-popover")?;
    app.wait_for("运行中 0 · 待复核 1")?;
    app.wait_for("id:running-jump-th_harbor_api")?;
    app.press("id:running-jump-th_harbor_api")?;
    app.wait_for("text:/供应商字段 v2 兼容适配草稿/")?;
    assert!(!app.screen().matches("id:running-popover")?);

    // 7. Starting a run on the review thread itself transitions to `review == 0, running == 1`
    //    (`● 运行中 1` in sidebar and `1 条线程运行中` on `今日`); starting another thread while
    //    `th_harbor_api` is back in review shows `● 运行中 2` and `1 条运行中 · 1 条待复核`.
    app.press("id:run-toggle-btn")?;
    app.wait_for("● 运行中 1")?;
    app.press("id:nav-today")?;
    app.wait_for("text:/5 件事等你定夺 · 2 个项目 · 1 条线程运行中/")?;

    app.press("id:sidebar-thread-th_harbor_api")?;
    app.press("id:run-toggle-btn")?;
    app.wait_for("● 待复核 1")?;
    app.press("id:sidebar-thread-th_harbor_sched")?;
    app.press("id:run-toggle-btn")?;
    app.wait_for("● 运行中 2")?;
    app.press("id:nav-today")?;
    app.wait_for("text:/5 件事等你定夺 · 2 个项目 · 1 条运行中 · 1 条待复核/")?;
    Ok(())
}

#[test]
fn html_artifact_opens_in_inspector_webview_with_browser_fallback() -> Result<(), String> {
    let mut app = start_desktop();

    // 1. Missing HTML artifact opens inspector in HTML Preview tab with graceful error + browser fallback.
    app.press("id:project-proj-harbor-roster")?;
    app.press("id:tab-threads")?;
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
    app.press("id:inspector-close-btn")?;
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

    // 1. Light/Dark toggle flips button label (`夜间` -> `日间` -> `夜间`) cleanly.
    app.wait_for("夜间")?;
    app.press("id:toggle-theme-btn")?;
    app.wait_for("日间")?;
    app.press("id:toggle-theme-btn")?;
    app.wait_for("夜间")?;

    // 2. Open `⌘K`; a non-empty query is cleared by the first Escape, and the second closes.
    app.press("id:open-cmdk-btn")?;
    app.wait_for("id:cmdk-overlay")?;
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
    app.wait_for("text:/当前共 5 项等你/")?;

    // 3. Re-open palette, search for `巡检文档库`, submit with Enter -> jumps directly to project.
    app.press("id:open-cmdk-btn")?;
    app.wait_for("id:cmdk-overlay")?;
    app.type_text("id:cmdk-input", "巡检文档库")?;
    app.submit("id:cmdk-input")?;
    assert!(!app.screen().matches("id:cmdk-overlay")?);
    app.wait_for("核对发布说明清单")?;

    // 4. Open project dossier & dispatch a brand-new thread via the bottom "派活开线程" input.
    app.press("id:tab-status")?;
    app.type_text("id:dossier-dispatch-input", "帮我整理本周发布说明变更点")?;
    app.press("id:dossier-dispatch-btn")?;
    app.wait_for("text:/已收到：「帮我整理本周发布说明变更点」/")?;
    Ok(())
}
