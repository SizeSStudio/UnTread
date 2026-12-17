//! Issue #464 desktop UI: the dossier's declared `项目视图` (static HTML page and loopback app)
//! opening in the `活页`, and outbox revision history with one-click restore. Demo / FakeHub only.

use std::ops::{Deref, DerefMut};
use std::sync::Mutex;

use nsh_engine::{EngineConfig, Environment, Points, Root, Size};
use nsh_testing::Headless;
use ut_client::fake_hub::FakeHub;
use ut_client::keystore::DeviceKeyStore;
use ut_client::platform::KeystoreBackend;
use ut_client::profile_store::PairedProfileStore;
use ut_protocol::api::types::OutboxId;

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

fn open_harbor_dossier(app: &mut TestApp) -> Result<(), String> {
    app.press("id:project-proj-harbor-roster")?;
    app.wait_for("id:project-dossier")?;
    Ok(())
}

fn inspector_ratio(app: &TestApp) -> Result<f32, String> {
    let screen = app.screen();
    let stage = screen.layout("id:main-stage")?.ok_or("stage")?.bounds;
    let insp = screen
        .layout("id:right-inspector")?
        .ok_or("inspector")?
        .bounds;
    Ok(insp.size.width.0 / stage.size.width.0)
}

#[test]
fn dossier_lists_declared_views_and_html_page_opens_in_the_inspector() -> Result<(), String> {
    let mut app = start_desktop();
    open_harbor_dossier(&mut app)?;

    // Both declared views sit in a quiet `项目视图` section with their kind tags.
    app.wait_for("id:dossier-views")?;
    app.wait_for("id:dossier-views >> text:项目视图")?;
    app.wait_for("id:dossier-view-overview >> text:总览看板")?;
    app.wait_for("id:dossier-view-overview >> text:页面")?;
    app.wait_for("id:dossier-view-ops_console >> text:本地运维台")?;
    app.wait_for("id:dossier-view-ops_console >> text:本地应用")?;
    app.wait_for("id:dossier-view-ops_console >> text:待检测")?;

    // `html_file` opens in the `活页` with its controls and the native WebView container.
    app.press("id:dossier-view-overview")?;
    app.wait_for("id:right-inspector")?;
    app.wait_for("id:inspector-project-view")?;
    app.wait_for("id:project-view-heading >> text:总览看板")?;
    app.wait_for("id:project-view-heading >> text:本地页面")?;
    app.wait_for("id:project-view-refresh-btn")?;
    app.wait_for("id:project-view-regenerate-btn")?;
    assert!(app.screen().enabled("id:project-view-browser-btn")?);
    app.wait_for("id:inspector-html-webview")?;
    app.wait_for("text:/^更新于 .+ · 校验 demo-sha-/")?;
    assert!(app.screen().selected("id:dossier-view-overview")?);

    // `全宽` widens the `活页` to its drag ceiling; `½` brings the preset back.
    app.press("id:inspector-width-full")?;
    assert!(app.screen().selected("id:inspector-width-full")?);
    assert!(!app.screen().selected("id:inspector-width-half")?);
    let full = inspector_ratio(&app)?;
    assert!((full - 0.78).abs() < 0.02, "全宽 ratio {full}");
    app.press("id:inspector-width-half")?;
    assert!(app.screen().selected("id:inspector-width-half")?);
    assert!(!app.screen().selected("id:inspector-width-full")?);

    // Refresh reloads the same page; `重新生成` runs the declared direct action.
    app.press("id:project-view-refresh-btn")?;
    app.wait_for("id:inspector-html-webview")?;
    app.press("id:project-view-regenerate-btn")?;
    app.wait_for("id:inspector-project-view")?;
    assert!(!app.screen().matches("id:project-view-error")?);
    Ok(())
}

#[test]
fn loopback_view_probes_health_and_mounts_the_loopback_webview() -> Result<(), String> {
    let mut app = start_desktop();
    open_harbor_dossier(&mut app)?;

    app.press("id:dossier-view-ops_console")?;
    app.wait_for("id:project-view-heading >> text:本地运维台")?;
    app.wait_for("id:project-view-heading >> text:本地应用")?;
    app.wait_for("id:project-view-online >> text:本地服务在线 · HTTP 200")?;
    app.wait_for("id:inspector-loopback-webview")?;
    assert!(!app.screen().matches("id:inspector-loopback-refused")?);
    assert!(!app.screen().matches("id:project-view-offline")?);
    // Loopback app has no `重新生成`; the browser opener accepts its validated loopback URL.
    assert!(!app.screen().matches("id:project-view-regenerate-btn")?);
    assert!(app.screen().enabled("id:project-view-browser-btn")?);
    app.press("id:project-view-browser-btn")?;

    // The dossier dot follows the probe result.
    app.wait_for("id:dossier-view-ops_console >> text:在线")?;

    // Re-probing keeps the app mounted.
    app.press("id:project-view-refresh-btn")?;
    app.wait_for("id:inspector-loopback-webview")?;

    // Switching to the HTML view swaps the body cleanly.
    app.press("id:dossier-view-overview")?;
    app.wait_for("id:inspector-html-webview")?;
    assert!(!app.screen().matches("id:inspector-loopback-webview")?);
    Ok(())
}

#[test]
fn outbox_revision_history_restores_v1_as_a_new_version() -> Result<(), String> {
    let demo = FakeHub::demo();
    let orig = &demo.outbox[&OutboxId::from("ob_harbor_vendor_2")];
    let orig_text = orig.text.clone();
    let orig_prefix = orig.content_hash[..8].to_owned();

    let mut app = start_desktop();
    open_harbor_dossier(&mut app)?;
    app.press("id:dossier-outbox-ob_harbor_vendor_2")?;
    app.wait_for("id:right-inspector")?;

    // One version: a folded `修订历史（1 版）`, nothing to restore.
    app.wait_for("id:outbox-revisions >> text:修订历史（1 版）")?;
    assert!(!app.screen().matches("id:outbox-rev-1")?);
    app.press("id:outbox-revisions-toggle")?;
    app.wait_for("id:outbox-rev-1 >> text:v1 · 当前")?;
    assert!(!app.screen().matches("id:outbox-restore-rev-1")?);
    app.press("id:outbox-revisions-toggle")?;
    assert!(!app.screen().matches("id:outbox-rev-1")?);

    // Edit + save -> v2; the older v1 becomes restorable.
    app.type_text("id:inspector-outbox-editor", "（改稿确认）")?;
    app.press("id:inspector-outbox-save-btn")?;
    app.wait_for("text:v2")?;
    app.press("id:outbox-revisions-toggle")?;
    app.wait_for("id:outbox-revisions >> text:修订历史（2 版）")?;
    app.wait_for("id:outbox-rev-2 >> text:v2 · 当前")?;
    app.wait_for("id:outbox-rev-2 >> text:/我 · /")?;
    app.wait_for("id:outbox-rev-1 >> text:/AI 巡检 · /")?;
    assert!(!app.screen().matches("id:outbox-restore-rev-2")?);
    app.wait_for("text:/作废旧审批，需重新确认后发送/")?;
    assert!(app.screen().enabled("id:outbox-restore-rev-1")?);

    // Unsaved edits disable restore (it would silently drop them).
    app.type_text("id:inspector-outbox-editor", "临时")?;
    assert!(!app.screen().enabled("id:outbox-restore-rev-1")?);
    app.wait_for("text:/先保存后再恢复/")?;
    app.clear("id:inspector-outbox-editor")?;
    app.type_text(
        "id:inspector-outbox-editor",
        &format!("{orig_text}（改稿确认）"),
    )?;
    assert!(app.screen().enabled("id:outbox-restore-rev-1")?);

    // Restore v1 -> v3 with v1's body and hash; history now has three versions.
    app.press("id:outbox-restore-rev-1")?;
    app.wait_for("text:v3")?;
    app.wait_for("id:outbox-revisions >> text:修订历史（3 版）")?;
    app.wait_for("id:outbox-rev-3 >> text:v3 · 当前")?;
    assert_eq!(
        app.screen().input_text("id:inspector-outbox-editor")?,
        Some(orig_text.as_str())
    );
    app.wait_for(&format!("text:/^校验码 {orig_prefix}/"))?;
    assert!(app.screen().enabled("id:outbox-restore-rev-1")?);
    assert!(app.screen().enabled("id:outbox-restore-rev-2")?);
    assert!(!app.screen().matches("id:outbox-restore-rev-3")?);

    // Approval lock stays: still one decision pending, still sendable after re-confirming.
    assert!(app.screen().enabled("id:outbox-one-click-send")?);
    app.press("id:nav-today")?;
    app.wait_for("id:nav-today-badge >> text:6")?;
    Ok(())
}

#[test]
fn non_editable_outbox_hides_revision_restore() -> Result<(), String> {
    let mut app = start_desktop();
    open_harbor_dossier(&mut app)?;
    app.press("id:dossier-outbox-ob_harbor_vendor_2")?;
    app.wait_for("id:right-inspector")?;
    app.type_text("id:inspector-outbox-editor", "（改稿）")?;
    app.press("id:inspector-outbox-save-btn")?;
    app.wait_for("text:v2")?;
    // Two versions: the history opens by itself.
    app.wait_for("id:outbox-restore-rev-1")?;

    // Discarding marks it rejected (and closes the `活页`); reopened from its timeline event, the
    // history stays readable but restore is gone.
    app.press("id:inspector-outbox-reject-btn")?;
    app.wait_for("id:nav-today-badge >> text:5")?;
    app.press("id:tl-event-ev_harbor_blk_vendor")?;
    app.press("id:inspector-event-open-outbox")?;
    app.wait_for("id:right-inspector >> text:/已拒绝/")?;
    app.wait_for("id:outbox-revisions >> text:修订历史（2 版）")?;
    app.wait_for("id:outbox-rev-1")?;
    assert!(!app.screen().matches("id:outbox-restore-rev-1")?);
    assert!(!app.screen().matches("id:outbox-revisions-note")?);

    // An `Unknown` (may already be sent) item never offers restore either.
    app.press("id:dossier-outbox-ob_harbor_unknown_4")?;
    app.wait_for("text:/可能已发出/")?;
    app.wait_for("id:outbox-revisions >> text:修订历史（1 版）")?;
    assert!(!app.screen().matches("id:outbox-revisions-note")?);
    Ok(())
}
