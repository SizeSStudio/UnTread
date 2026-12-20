//! Wave 2 soul layer desktop UI: the `今日` water level, last night's memory diff and learned strip,
//! 3-tier waiting snooze in the queue and the `活页`, and the 通用 settings groups for learned style
//! and nightly memory governance. Demo / FakeHub only.

use std::ops::{Deref, DerefMut};
use std::sync::Mutex;
use std::time::Duration;

use nsh_engine::{EngineConfig, Environment, Points, Root, Size};
use nsh_testing::Headless;
use ut_client::keystore::DeviceKeyStore;
use ut_client::platform::KeystoreBackend;
use ut_client::profile_store::PairedProfileStore;

/// How long a removed element may take to leave the screen.
const GONE: Duration = Duration::from_secs(5);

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

fn open_general_settings(app: &mut TestApp) -> Result<(), String> {
    app.press("id:nav-settings")?;
    app.wait_for("id:settings-view")?;
    app.press("id:settings-nav-general")?;
    app.wait_for("id:settings-soul")?;
    Ok(())
}

#[test]
fn today_water_level_toggles_between_rest_and_normal() -> Result<(), String> {
    let mut app = start_desktop();
    app.wait_for("id:today-soul-strip")?;

    // Normal: a quiet `切至省心`, no rest badge; last night's buffer shows as a soft pill.
    app.wait_for("id:today-water-level-toggle >> text:切至省心")?;
    assert!(!app.screen().matches("id:today-water-level-badge")?);
    app.wait_for("id:today-buffered-night-badge >> text:夜里暂存 1 条")?;

    // Rest: `省心中 · 第 1 天` with `恢复常态`.
    app.press("id:today-water-level-toggle")?;
    app.wait_for("id:today-water-level-badge >> text:省心中 · 第 1 天")?;
    app.wait_for("id:today-water-level-toggle >> text:恢复常态")?;

    // Back to normal.
    app.press("id:today-water-level-toggle")?;
    app.wait_for_gone("id:today-water-level-badge", GONE)?;
    app.wait_for("id:today-water-level-toggle >> text:切至省心")?;
    Ok(())
}

#[test]
fn today_dream_diff_rolls_back_and_learned_strip_vetoes() -> Result<(), String> {
    let mut app = start_desktop();

    // Low-frequency memory context stays collapsed until it is useful.
    app.wait_for("id:today-memory-toggle")?;
    assert!(!app.screen().matches("id:today-dream-diff")?);
    app.press("id:today-memory-toggle")?;

    // Last night's memory diff: summary, compact per-file counts, lines only on demand.
    app.wait_for("id:today-dream-diff >> text:昨晚记忆变动")?;
    app.wait_for("text:昨晚记忆改了 1 处：USER.md +1")?;
    assert!(app.screen().matches("id:today-dream-summary")?);
    app.wait_for("id:today-dream-diff >> text:+1 / -0")?;
    assert!(!app.screen().matches("text:/先给结论再列要点/")?);
    app.press("id:today-dream-expand-btn")?;
    app.wait_for("id:today-dream-diff >> text:/^\\+ .*先给结论再列要点/")?;

    // Learned strip with an inline `否决`.
    app.wait_for("id:today-learned-strip >> text:对外邮件先亮结论，少用客套铺垫")?;
    app.press("id:today-learned-veto-ln_demo_style_1")?;
    app.wait_for_gone("id:today-learned-strip", GONE)?;

    // Rolling back hides the card.
    app.press("id:today-dream-rollback-btn")?;
    app.wait_for_gone("id:today-dream-diff", GONE)?;
    Ok(())
}

#[test]
fn waiting_snooze_chips_show_a_snoozed_until_pill() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:nav-waiting")?;
    app.wait_for("text:/以我名义发送邮件给 供应商联系人/")?;

    // Three quiet presets on the pending card, nothing snoozed yet.
    app.wait_for("id:waiting-snooze-ap_send_vendor-tonight >> text:今晚 20:00")?;
    app.wait_for("id:waiting-snooze-ap_send_vendor-tomorrow_morning >> text:明早 08:30")?;
    app.wait_for("id:waiting-snooze-ap_send_vendor-next_monday >> text:下周一 08:30")?;
    assert!(!app.screen().matches("id:waiting-snoozed-ap_send_vendor")?);

    app.press("id:waiting-snooze-ap_send_vendor-tomorrow_morning")?;
    app.wait_for("id:waiting-snoozed-ap_send_vendor >> text:/^已暂缓至 .*\\d{2}:\\d{2}$/")?;
    // The card stays actionable; the chips stay for a different preset.
    app.wait_for("id:waiting-snooze-ap_send_vendor-tonight")?;
    Ok(())
}

#[test]
fn inspector_approval_body_offers_the_same_snooze_row() -> Result<(), String> {
    let mut app = start_desktop();
    // `处理 →` on the pending ask opens its approval card in the `活页`.
    app.press("id:today-action-approval-ap_ask_shift")?;
    app.wait_for("id:right-inspector")?;
    app.wait_for("text:/夜班跨日津贴按起算日还是结束日归属/")?;
    app.wait_for("id:inspector-snooze-row")?;
    app.wait_for("id:inspector-snooze-tonight >> text:今晚 20:00")?;
    assert!(!app.screen().matches("id:inspector-snoozed")?);
    app.press("id:inspector-snooze-next_monday")?;
    app.wait_for("id:inspector-snoozed >> text:/^已暂缓至 /")?;
    Ok(())
}

#[test]
fn settings_learned_and_dream_sections_veto_rollback_and_forget() -> Result<(), String> {
    let mut app = start_desktop();
    open_general_settings(&mut app)?;

    // 水位与提醒节奏: current level, today's cap, toggle.
    app.wait_for("id:settings-row-water-level >> text:常态")?;
    app.wait_for("id:settings-proactive-cap >> text:2 / 6")?;
    app.wait_for("text:/今天已主动推送 2 条，上限 6 条；攒到明早 1 条/")?;
    app.press("id:settings-water-level-toggle")?;
    app.wait_for("id:settings-row-water-level >> text:省心中 · 第 1 天")?;
    app.wait_for("id:settings-water-level-toggle >> text:恢复常态")?;
    app.press("id:settings-water-level-toggle")?;
    app.wait_for("id:settings-row-water-level >> text:常态")?;

    // 学到的: the learned item with kind, domain and provenance in words; domain filters.
    app.wait_for("id:settings-learned-section >> text:学到的（风格与记忆）")?;
    app.wait_for("id:settings-learned-ln_demo_style_1 >> text:对外邮件先亮结论，少用客套铺垫")?;
    app.wait_for("id:settings-learned-ln_demo_style_1 >> text:风格要点")?;
    app.wait_for("id:settings-learned-ln_demo_style_1 >> text:工作")?;
    app.wait_for("id:settings-learned-ln_demo_style_1 >> text:来自外发定稿 · 对 供应商接口人")?;
    assert!(!app.screen().matches("text:/ob_harbor_vendor_2/")?);
    app.press("id:settings-learned-filter-personal")?;
    app.wait_for("id:settings-learned-empty")?;
    assert!(
        app.screen()
            .selected("id:settings-learned-filter-personal")?
    );
    app.press("id:settings-learned-filter-work")?;
    app.wait_for("id:settings-learned-ln_demo_style_1")?;
    app.press("id:settings-learned-filter-all")?;
    app.press("id:settings-learned-veto-ln_demo_style_1")?;
    app.wait_for_gone("id:settings-learned-ln_demo_style_1", GONE)?;
    app.wait_for("id:settings-learned-empty")?;

    // 夜间记忆沉淀: roll back the run, which then shows as `已回滚`.
    app.wait_for("id:settings-dream-dream_demo_1 >> text:昨晚记忆改了 1 处：USER.md +1")?;
    app.wait_for("id:settings-dream-dream_demo_1 >> text:/USER.md \\+1 \\/ -0/")?;
    app.press("id:settings-dream-rollback-dream_demo_1")?;
    app.wait_for("id:settings-dream-rolled-dream_demo_1 >> text:已回滚")?;
    assert!(
        !app.screen()
            .matches("id:settings-dream-rollback-dream_demo_1")?
    );

    // 显式遗忘: needs a file and a line; the fields clear after submit.
    assert!(!app.screen().enabled("id:settings-forget-submit")?);
    app.type_text("id:settings-forget-path", "USER.md")?;
    assert!(!app.screen().enabled("id:settings-forget-submit")?);
    app.type_text("id:settings-forget-line", "- 演示：一条要遗忘的记忆")?;
    app.type_text("id:settings-forget-reason", "不再适用")?;
    assert!(app.screen().enabled("id:settings-forget-submit")?);
    app.press("id:settings-forget-submit")?;
    app.wait_for("text:/已遗忘 USER.md 中的该条记忆/")?;
    assert!(!app.screen().matches("text:/演示：一条要遗忘的记忆/")?);
    assert!(!app.screen().enabled("id:settings-forget-submit")?);
    Ok(())
}

#[test]
fn rule_candidates_from_waiting_show_both_sources_and_support_undo() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:nav-waiting")?;
    app.wait_for("id:waiting-rule-candidates")?;
    app.press("id:waiting-rule-candidates")?;
    app.wait_for("id:settings-rule-candidates-question")?;
    app.wait_for("id:settings-rule-candidate-rule_demo >> text:/主对话 · .*\\d{2}:\\d{2}/")?;
    app.wait_for(
        "id:settings-rule-candidate-rule_demo >> text:/修复夜班跨日排班冲突 · .*\\d{2}:\\d{2}/",
    )?;
    app.press("id:settings-rule-accept-rule_demo")?;
    app.wait_for("id:settings-rule-undo-rule_demo")?;
    app.wait_for_gone("id:settings-rule-candidates-question", GONE)?;
    app.press("id:settings-rule-undo-rule_demo")?;
    app.wait_for("id:settings-rule-candidates-empty")?;
    Ok(())
}

#[test]
fn rule_candidates_edit_cancel_reject_and_rewrite() -> Result<(), String> {
    let mut app = start_desktop();
    open_general_settings(&mut app)?;
    app.press("id:settings-rule-edit-rule_demo")?;
    app.press("id:settings-rule-rewrite-rule_demo-cancel")?;
    app.press("id:settings-rule-reject-rule_demo")?;
    app.wait_for("id:settings-rule-candidates-empty")?;
    app.press("id:settings-rule-candidates-refresh")?;
    assert!(
        !app.screen()
            .matches("id:settings-rule-candidates-question")?
    );
    drop(app);

    let mut app = start_desktop();
    open_general_settings(&mut app)?;
    app.press("id:settings-rule-edit-rule_demo")?;
    app.type_text("id:settings-rule-rewrite-rule_demo", "附上日期")?;
    app.press("id:settings-rule-rewrite-submit-rule_demo")?;
    app.wait_for("id:settings-rule-candidate-rule_demo >> text:/附上日期/")?;
    app.wait_for("id:settings-rule-undo-rule_demo")?;
    Ok(())
}

#[test]
fn settings_search_finds_the_soul_groups_in_general() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:nav-settings")?;
    app.wait_for("id:settings-view")?;
    app.type_text("id:settings-search-input", "省心")?;
    app.wait_for("id:settings-nav-general")?;
    assert!(!app.screen().matches("id:settings-nav-appearance")?);
    app.submit("id:settings-search-input")?;
    app.wait_for("id:settings-water-level-section")?;
    Ok(())
}
