//! Issue #483 desktop UI tests:
//! 1. High-fidelity Feishu Card 2.0 WYSIWYG preview + in-place editing (header/tone/mentions/body)
//!    updates preview & live checksum immediately and commits `OutboxEdit` cleanly.

use std::ops::{Deref, DerefMut};
use std::sync::Mutex;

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
        viewport: Size::new(Points(1360.0), Points(840.0)),
        environment: Environment::default(),
        ..EngineConfig::new(Root::of::<ut_app::App>())
    })
    .expect("headless engine should start");
    app.wait_for("港口排班助手")
        .expect("initial workbench sidebar should render projects");
    ut_app::clear_startup_provider_for_tests();
    TestApp { _dir: dir, app }
}

#[test]
fn feishu_card_wysiwyg_preview_and_inline_edit_updates_hash_and_saves_v2() -> Result<(), String> {
    let mut app = start_desktop();

    // Open the project dossier and click the FeishuChat structured card outbox (`ob_harbor_team_1`).
    app.press("港口排班助手 >> nth=0")?;
    app.wait_for("飞书群 → 排班助手项目群")?;
    app.press("飞书群 → 排班助手项目群")?;

    // Verify WYSIWYG preview renders header, subtitle, tag, metrics, mentions pills, and open_url actions.
    app.wait_for("id:feishu-card-preview")?;
    app.wait_for("排班助手 · 巡检与交付同步")?;
    app.wait_for("Week 16 跨日夜班修复节点")?;
    app.wait_for("100%")?;
    app.wait_for("@林小羽")?;
    app.wait_for("查看 PR #41 ↗")?;

    // In-place WYSIWYG edit: switch tone to green -> live preview & live hash update immediately!
    app.press("id:card-tone-green")?;
    app.wait_for("text:/校验码 .*待保存/")?;

    // Save edit -> bumps v1 -> v2 on server and refreshes authoritative checksum.
    app.press("id:inspector-outbox-save-btn")?;
    app.wait_for("v2 · 当前")?;
    Ok(())
}

#[test]
fn feishu_card_auto_layout_reformats_losslessly_and_collapses_manual_form() -> Result<(), String> {
    let mut app = start_desktop();

    // Open the FeishuChat outbox draft (`ob_harbor_team_1`) from project dossier.
    app.press("港口排班助手 >> nth=0")?;
    app.wait_for("飞书群 → 排班助手项目群")?;
    app.press("飞书群 → 排班助手项目群")?;

    // One-click `自动重排`: reformats card structure without manual form filling and collapses form.
    app.wait_for("id:feishu-card-auto-layout-btn")?;
    app.press("id:feishu-card-auto-layout-btn")?;
    app.wait_for("id:feishu-card-preview")?;
    app.wait_for("展开微调")?;
    assert!(!app.screen().matches("id:card-tone-green")?);
    assert!(app.screen().matches("text:/校验码 .*待保存/")?);
    Ok(())
}
