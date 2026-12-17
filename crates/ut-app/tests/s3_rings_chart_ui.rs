//! Deterministic S3 UI coverage for the five-ring overview and owner workspace.
//! Birth data below is deliberately fictitious and must never be replaced with instance data.

use std::ops::{Deref, DerefMut};
use std::sync::Mutex;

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

fn start() -> TestApp {
    let _guard = STARTUP_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    ut_app::disable_os_browser_spawn_for_tests();
    let dir = tempfile::TempDir::new().expect("temporary profile directory");
    let slot = Mutex::new(Some(ut_app::StartupBackend {
        profile_store: Some(PairedProfileStore::new(dir.path())),
        keystore: DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain),
    }));
    ut_app::set_startup_provider_for_tests(move || {
        slot.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .expect("headless startup provider is consumed once")
    });
    let mut app = Headless::start(EngineConfig {
        viewport: Size::new(Points(1360.0), Points(840.0)),
        environment: Environment {
            os: Os::default(),
            ..Environment::default()
        },
        ..EngineConfig::new(Root::of::<ut_app::App>())
    })
    .expect("headless engine should start");
    app.wait_for("id:nav-more")
        .expect("demo workbench should render");
    ut_app::clear_startup_provider_for_tests();
    TestApp { _dir: dir, app }
}

#[test]
fn five_rings_view_shows_all_five_rings_metrics_and_focus_filter() -> Result<(), String> {
    let mut app = start();
    app.press("id:nav-more")?;
    app.press("id:nav-five-rings")?;
    app.wait_for("id:five-rings-view")?;
    for (id, ring, metric) in [
        ("do", "办", "待定夺"),
        ("read", "读", "知识库"),
        ("cross", "参", "7 日脉络"),
        ("aware", "觉", "复盘档案"),
        ("change", "改", "演化记录"),
    ] {
        app.wait_for(&format!("id:ring-tab-{id} >> text:{ring}"))?;
        app.wait_for(&format!("id:ring-card-{id} >> text:{metric}"))?;
    }
    app.wait_for("id:ring-card-read >> text:42")?;

    // A tab narrows the detail cards while leaving the five-ring strip available.
    app.press("id:ring-tab-do")?;
    app.wait_for("id:ring-card-do")?;
    assert!(!app.screen().matches("id:ring-card-read")?);
    assert!(!app.screen().matches("id:ring-card-cross")?);
    app.press("id:ring-tab-do")?;
    app.wait_for("id:ring-card-read")?;
    app.wait_for("id:ring-card-change")?;

    // Refresh is explicit and remains non-blocking in the headless fake hub.
    app.press("id:five-rings-refresh-btn")?;
    app.wait_for("id:ring-card-aware")?;
    app.press("id:ring-tab-read")?;
    assert!(app.screen().selected("id:ring-tab-read")?);
    app.press("id:ring-all")?;
    app.wait_for("id:ring-card-do")?;
    app.press("id:ring-highlight-read-0")?;
    app.wait_for("id:knowledge-view")?;
    app.press("id:nav-more")?;
    app.press("id:nav-five-rings")?;
    app.press("id:ring-highlight-do-0")?;
    app.wait_for("id:board-view")?;

    // Clicking a `self:<path>` highlight on 觉 must land directly on the `self` reader tab,
    // and later clicking `chart` (`nav-chart`) must return cleanly to `bazi` (no sticky `self` hijack).
    app.press("id:nav-more")?;
    app.press("id:nav-five-rings")?;
    app.wait_for("id:ring-highlight-aware-0")?;
    app.press("id:ring-highlight-aware-0")?;
    app.wait_for("id:chart-view")?;
    assert!(app.screen().selected("id:chart-tab-self")?);
    app.wait_for("id:self-page-reader")?;

    app.press("id:nav-more")?;
    app.press("id:nav-five-rings")?;
    app.wait_for("id:five-rings-view")?;
    app.press("id:nav-more")?;
    app.press("id:nav-chart")?;
    app.wait_for("id:chart-view")?;
    assert!(app.screen().selected("id:chart-tab-bazi")?);
    Ok(())
}

#[test]
fn chart_view_shows_privacy_badge_bazi_palaces_self_page_and_profile_save() -> Result<(), String> {
    let mut app = start();
    app.press("id:nav-more")?;
    app.press("id:nav-chart")?;
    app.wait_for("id:chart-view")?;
    app.wait_for("text:仅本人可见 · 不入知识库")?;
    app.press("id:chart-refresh-btn")?;
    app.wait_for("id:chart-summary")?;
    app.wait_for("id:chart-diagram")?;
    app.wait_for("id:chart-export-bazi-png")?;
    for (i, pillar) in ["年柱", "月柱", "日柱", "时柱"].iter().enumerate() {
        app.wait_for(&format!("id:chart-pillar-{i} >> text:{pillar}"))?;
    }
    app.wait_for("id:chart-pillar-0 >> text:壬申")?;
    app.wait_for("id:chart-pillar-2 >> text:大林木 · 日主")?;

    app.press("id:chart-tab-palace")?;
    app.wait_for("id:chart-export-palace-png")?;
    app.wait_for("id:chart-diagram")?;
    assert!(!app.screen().matches("id:chart-pillar-0")?);
    for (i, palace) in [
        "命宫", "兄弟", "夫妻", "子女", "财帛", "疾厄", "迁移", "交友", "官禄", "田宅", "福德",
        "父母",
    ]
    .iter()
    .enumerate()
    {
        app.wait_for(&format!("id:chart-palace-{i} >> text:{palace}"))?;
    }

    app.press("id:chart-tab-self")?;
    app.wait_for("id:self-page-self-reviews-2026-12-md")?;
    app.press("id:self-page-self-reviews-2026-12-md")?;
    app.wait_for("id:self-page-reader")?;
    app.wait_for("id:self-page-reader >> text:2026-12 月度复盘（演示）")?;
    assert!(
        app.screen()
            .selected("id:self-page-self-reviews-2026-12-md")?
    );

    app.press("id:chart-tab-profile")?;
    app.wait_for("id:chart-profile-form")?;
    app.clear("id:chart-input-date")?;
    assert!(!app.screen().enabled("id:chart-save-profile-btn")?);
    app.wait_for("text:请填写出生日期和出生时间。")?;

    // A rejected save (malformed date) must keep the profile form mounted with the user's edits
    // and display the error instead of unmounting the form or switching tabs.
    app.type_text("id:chart-input-date", "1992/06/15")?;
    app.press("id:chart-save-profile-btn")?;
    app.wait_for("id:chart-error")?;
    app.wait_for("id:chart-profile-form")?;
    assert!(app.screen().selected("id:chart-tab-profile")?);

    app.clear("id:chart-input-date")?;
    app.type_text("id:chart-input-date", "1992-06-15")?;
    app.clear("id:chart-input-time")?;
    assert!(!app.screen().enabled("id:chart-save-profile-btn")?);
    app.type_text("id:chart-input-time", "09:30")?;
    app.press("id:chart-gender-female")?;
    assert!(app.screen().selected("id:chart-gender-female")?);
    app.press("id:chart-gender-male")?;
    app.clear("id:chart-input-timezone")?;
    app.type_text("id:chart-input-timezone", "UTC+8")?;
    app.clear("id:chart-input-place")?;
    app.type_text("id:chart-input-place", "虚构示例城")?;
    assert!(app.screen().enabled("id:chart-save-profile-btn")?);
    app.press("id:chart-save-profile-btn")?;
    app.wait_for("text:公历 1992-06-15 09:30 · 农历 壬申年七月十七 巳时 · 生肖 猴")?;
    app.wait_for("id:chart-pillar-0")?;
    assert!(app.screen().selected("id:chart-tab-bazi")?);
    assert!(!app.screen().matches("id:chart-error")?);
    Ok(())
}
