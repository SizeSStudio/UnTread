//! End-to-end desktop flows over the fictional hub, including B1's settings and sidebar.
use std::sync::Mutex;

use nsh_engine::{EngineConfig, Points, Root, Size};
use nsh_testing::Headless;
use ut_client::keystore::DeviceKeyStore;
use ut_client::platform::KeystoreBackend;
use ut_client::profile_store::PairedProfileStore;

fn desktop() -> (tempfile::TempDir, Headless) {
    static STARTUP: Mutex<()> = Mutex::new(());
    let _guard = STARTUP.lock().unwrap_or_else(|e| e.into_inner());
    ut_app::disable_os_browser_spawn_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let backend = Mutex::new(Some(ut_app::StartupBackend {
        profile_store: Some(PairedProfileStore::new(dir.path())),
        keystore: DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain),
    }));
    ut_app::set_startup_provider_for_tests(move || backend.lock().unwrap().take().unwrap());
    let mut app = Headless::start(EngineConfig {
        viewport: Size::new(Points(1360.0), Points(840.0)),
        ..EngineConfig::new(Root::of::<ut_app::App>())
    })
    .unwrap();
    app.wait_for("id:nav-knowledge").unwrap();
    ut_app::clear_startup_provider_for_tests();
    (dir, app)
}

#[test]
fn knowledge_filters_keep_the_query_and_open_the_matching_excerpt() -> Result<(), String> {
    let (_dir, mut app) = desktop();
    app.press("id:nav-knowledge")?;
    for label in ["文档 4", "片段 128", "事件 87", "主题 42", "待入库 3"] {
        app.wait_for(&format!("id:kb-overview >> text:{label}"))?;
    }
    let input = "id:knowledge-search-input";
    app.type_text(input, "排")?;
    app.wait_for("id:kb-initial-empty")?;
    assert!(!app.screen().matches("id:kb-hit-0")?);
    app.type_text(input, "班 ")?;
    app.type_text(input, "规则")?;
    app.press("id:kb-domain-work")?;
    app.wait_for("id:kb-hit-0 >> text:排班规则手册 v3")?;
    assert!(app.screen().selected("id:kb-domain-work")?);
    assert_eq!(app.screen().input_text(input)?, Some("排班 规则"));
    app.press("id:kb-domain-personal")?;
    app.wait_for("未找到匹配内容")?;
    assert!(!app.screen().matches("id:kb-hit-0")?);
    app.press("id:kb-clear-filters")?;
    assert!(app.screen().selected("id:kb-domain-all")?);
    app.press("id:kb-hit-0")?;
    app.wait_for("id:inspector-kb-snippet >> text:/跨日夜班以起算日为准/")?;
    assert!(app.screen().selected("id:kb-hit-0")?);
    app.press("id:inspector-close-btn")?;
    app.press("id:open-cmdk-btn")?;
    app.type_text("id:cmdk-input", "值班交接")?;
    app.press_key("Escape")?;
    app.press_key("Escape")?;
    app.wait_for("id:kb-hit-0 >> text:排班规则手册 v3")?;
    assert_eq!(app.screen().input_text(input)?, Some("排班 规则"));
    app.clear(input)?;
    app.press("id:kb-quick-query-1")?;
    app.wait_for("id:kb-hit-0")?;
    app.press("id:kb-hit-0")?;
    app.wait_for("id:inspector-kb-hit >> text:发布说明模板")?;
    Ok(())
}

#[test]
fn knowledge_from_sidebar_and_no_results_reset() -> Result<(), String> {
    let (_dir, mut app) = desktop();
    app.press("id:nav-today")?;
    assert!(!app.screen().matches("id:today-open-knowledge")?);
    app.press("id:nav-knowledge")?;
    app.type_text("id:knowledge-search-input", "不存在的词条")?;
    app.wait_for("id:kb-no-results")?;
    app.press("id:kb-clear-filters")?;
    app.wait_for("id:kb-initial-empty")?;
    assert_eq!(
        app.screen().input_text("id:knowledge-search-input")?,
        Some("")
    );
    Ok(())
}

#[test]
fn project_confirmation_is_scoped_and_archive_can_be_undone() -> Result<(), String> {
    let (_dir, mut app) = desktop();
    let first = "id:project-proj-harbor-roster";
    let second = "id:project-proj-ops-handbook";
    app.press(first)?;
    app.wait_for("id:project-dossier")?;
    app.wait_for("text:/业务状态 · 需关注/")?;
    app.press("id:action-run-sync-docs")?;
    app.wait_for("id:action-confirm-prompt")?;
    app.wait_for("text:/确认执行「同步文档站」？将在目标节点上运行并记录输出到新线程。/")?;
    app.press("id:action-cancel-btn")?;
    app.press("id:project-archive-btn")?;
    app.wait_for("id:project-archive-confirm-bar")?;
    app.press(second)?;
    app.wait_for("id:project-dossier")?;
    app.wait_for("text:/系统巡检 · 成功 · 20/")?;
    assert!(!app.screen().matches("id:project-archive-confirm-bar")?);
    app.press("id:project-archive-btn")?;
    app.press("id:project-archive-cancel-btn")?;
    assert!(!app.screen().matches("id:project-archive-confirm-bar")?);
    app.press("id:project-archive-btn")?;
    app.press("id:project-archive-confirm-btn")?;
    app.wait_for("id:today-scroll")?;
    assert!(app.screen().matches(first)?);
    assert!(!app.screen().matches(second)?);
    app.press("id:nav-settings")?;
    app.press("id:settings-nav-archived")?;
    app.press("id:archived-project-restore-proj-ops-handbook")?;
    app.wait_for(second)?;
    Ok(())
}

#[test]
fn collaboration_switches_lanes_and_progress_without_losing_the_draft() -> Result<(), String> {
    let (_dir, mut app) = desktop();
    app.press("id:project-proj-harbor-roster")?;
    app.press("id:sidebar-thread-th_harbor_sched")?;
    app.type_text("id:composer-input", "先留一份草稿")?;
    app.press("id:toggle-progress-btn")?;
    app.wait_for("协作与进度")?;
    app.wait_for("id:sibling-th_harbor_api >> text:待复核")?;
    assert!(!app.screen().matches("id:sibling-th_handbook_sync")?);
    assert!(!app.screen().matches("id:sibling-th_harbor_sched")?);
    app.wait_for("id:progress-goal >> text:修复跨日夜班重叠漏判并补齐测试")?;
    app.wait_for("id:progress-done >> text:/新增 3 条边界单测/")?;
    app.wait_for("id:progress-next >> text:/等待确认/")?;
    app.wait_for("id:progress-constraints >> text:不改动历史排班导出格式")?;
    app.press("id:sibling-switch-th_harbor_api")?;
    app.wait_for("text:/供应商字段 v2 兼容适配草稿/")?;
    app.wait_for("id:progress-empty")?;
    assert!(!app.screen().matches("id:progress-goal")?);
    app.press("id:sibling-switch-th_harbor_sched")?;
    app.wait_for("id:progress-goal")?;
    assert_eq!(
        app.screen().input_text("id:composer-input")?,
        Some("先留一份草稿")
    );
    Ok(())
}

#[test]
fn attachment_hint_tracks_unsaved_text_without_blocking_confirmation() -> Result<(), String> {
    let (_dir, mut app) = desktop();
    app.press("id:project-proj-harbor-roster")?;
    app.press("id:dossier-outbox-ob_harbor_vendor_2")?;
    let editor = "id:inspector-outbox-editor";
    let reminder = "id:outbox-attachment-reminder";
    let send = "id:outbox-one-click-send";
    app.clear(editor)?;
    app.type_text(editor, "本次无附件")?;
    assert!(!app.screen().matches(reminder)?);
    app.type_text(editor, "，细节见附件。")?;
    app.wait_for(reminder)?;
    assert!(!app.screen().enabled(send)?);
    app.press("id:inspector-outbox-save-btn")?;
    app.wait_for("v2")?;
    // Only a saved draft can be approved.
    app.wait_for(reminder)?;
    assert!(app.screen().enabled(send)?);
    app.press(send)?;
    app.wait_for("id:right-inspector >> text:/已批待发/")?;
    assert!(!app.screen().matches(send)?);
    assert!(!app.screen().matches(reminder)?);
    Ok(())
}
