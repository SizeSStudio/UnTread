//! Headless UI flows for the v0.30 desktop workbench via `nsh_testing::Headless` (12 §5.1, §5.3).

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
    app.wait_for("等你 4")?;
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
    app.wait_for("等你 4")?;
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
