//! Wave 3 five-ring life workbench: 办事体检 under 办, 随手记 / 身体 / 时间线 under 读, offline
//! 六爻 and the append-only ledgers under 参, 前瞻 and 复盘 under 觉, 习气与节律 and the
//! 「谁先看见」 mirror under 改, plus the global `⌘⇧N` 随手记 sheet. Demo / FakeHub only; every
//! string typed below is fictional.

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

fn start() -> TestApp {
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
        viewport: Size::new(Points(1360.0), Points(1600.0)),
        environment: Environment::default(),
        ..EngineConfig::new(Root::of::<ut_app::App>())
    })
    .expect("headless engine should start");
    app.wait_for("id:nav-more")
        .expect("demo workbench should render");
    ut_app::clear_startup_provider_for_tests();
    TestApp { _dir: dir, app }
}

fn open_ring(app: &mut TestApp, ring: &str) -> Result<(), String> {
    app.press("id:nav-more")?;
    app.press("id:nav-five-rings")?;
    app.wait_for("id:five-rings-view")?;
    app.wait_for(&format!("id:ring-tab-{ring}"))?;
    app.press(&format!("id:ring-tab-{ring}"))?;
    app.wait_for(&format!("id:life-panel-{ring}"))?;
    Ok(())
}

#[test]
fn do_ring_shows_the_weekly_work_checkup_as_plain_metrics() -> Result<(), String> {
    let mut app = start();
    app.press("id:nav-more")?;
    app.press("id:nav-five-rings")?;
    app.wait_for("id:five-rings-view")?;

    // The overview keeps every card and adds a one-line way into 办.
    app.wait_for("id:ring-card-read")?;
    app.wait_for("id:life-weekly-preview >> text:本周办事体检")?;
    app.press("id:life-weekly-preview")?;
    app.wait_for("id:life-weekly-checkup-card")?;
    assert!(app.screen().selected("id:ring-tab-do")?);
    assert!(!app.screen().matches("id:ring-card-read")?);
    assert!(!app.screen().matches("id:life-weekly-preview")?);

    app.wait_for("id:life-weekly-checkup-card >> text:2026-11-30 – 2026-12-06")?;
    for (key, label, value) in [
        ("tasks_done", "完成任务", "7"),
        ("outbox_approved", "外发批准", "5"),
        ("outbox_edited", "本人改稿", "2"),
        ("outbox_rejected", "外发拒绝", "1"),
        ("open_risks", "未结风险", "1"),
        ("waiting_pending", "待定夺", "2"),
        ("proactive", "今日主动 / 上限", "2 / 6"),
    ] {
        app.wait_for(&format!("id:life-checkup-{key} >> text:{label}"))?;
        app.wait_for(&format!("id:life-checkup-{key} >> text:{value}"))?;
    }
    app.wait_for(
        "id:life-weekly-checkup-card >> text:近 7 天完成任务 7 项；外发批准 5（本人改稿 2、拒绝 1）；未结风险 1 项；待处理 2 项。",
    )?;

    // Facts only: no proposal to accept.
    assert!(
        !app.screen()
            .matches("id:life-weekly-checkup-card >> text:/提案|建议/")?
    );

    // Back to all five: the summary cards and the preview return.
    app.press("id:ring-all")?;
    app.wait_for("id:ring-card-change")?;
    app.wait_for("id:life-weekly-preview")?;
    assert!(!app.screen().matches("id:life-weekly-checkup-card")?);
    Ok(())
}

#[test]
fn read_ring_captures_a_note_logs_the_body_and_shows_both_on_the_timeline() -> Result<(), String> {
    let mut app = start();
    open_ring(&mut app, "read")?;

    // 3 秒随手记: the demo note, then a new one on top of the list and the timeline.
    app.wait_for("id:life-note-list >> text:今天先把关键接口边界说透，其余留到明天晨报")?;
    assert!(!app.screen().enabled("id:life-note-submit-btn")?);
    app.type_text("id:life-note-input", "虚构：午饭后十分钟整理桌面")?;
    app.press("id:life-note-submit-btn")?;
    app.wait_for("id:life-note-list >> text:虚构：午饭后十分钟整理桌面")?;
    app.wait_for("id:life-timeline-list >> text:虚构：午饭后十分钟整理桌面")?;
    assert_eq!(
        app.screen()
            .input_text("id:life-note-input")?
            .unwrap_or_default(),
        ""
    );
    assert!(!app.screen().enabled("id:life-note-submit-btn")?);

    // 身体档案: one line, sleep hours and energy.
    app.wait_for("id:life-body-list >> text:2026-12-06 · 昨晚睡得稳，上午思路清晰")?;
    app.type_text("id:body-summary-input", "虚构：午睡二十分钟后头脑清爽")?;
    app.type_text("id:body-sleep-input", "7.5")?;
    app.press("id:body-energy-seg-4")?;
    assert!(app.screen().selected("id:body-energy-seg-4")?);
    app.press("id:body-submit-btn")?;
    app.wait_for("id:life-body-list >> text:2026-12-15 · 虚构：午睡二十分钟后头脑清爽")?;
    app.wait_for("id:life-body-list >> text:睡 7.5 小时 · 精力 4/5")?;
    app.wait_for("id:life-timeline-list >> text:2026-12-15 · 虚构：午睡二十分钟后头脑清爽")?;
    // No decline in the demo, so no 省心 prompt.
    assert!(!app.screen().matches("id:life-body-decline-hint")?);
    Ok(())
}

#[test]
fn cross_ring_casts_liuyao_and_appends_revisits_without_touching_the_frozen_text()
-> Result<(), String> {
    let mut app = start();
    open_ring(&mut app, "cross")?;

    // Offline cast: needs a question; numbers need three positive integers.
    assert!(!app.screen().enabled("id:liuyao-cast-btn")?);
    app.type_text(
        "id:liuyao-question-input",
        "虚构：下周小组分享是否换成案例拆解",
    )?;
    assert!(app.screen().enabled("id:liuyao-cast-btn")?);
    app.press("id:liuyao-method-numbers")?;
    app.wait_for("id:liuyao-numbers-input")?;
    assert!(!app.screen().enabled("id:liuyao-cast-btn")?);
    app.type_text("id:liuyao-numbers-input", "3 8 5")?;
    assert!(app.screen().enabled("id:liuyao-cast-btn")?);
    app.press("id:liuyao-cast-btn")?;

    app.wait_for("id:liuyao-result-card >> text:地天泰 → 地泽临")?;
    app.wait_for("id:liuyao-result-card >> text:坤宫 · 土")?;
    app.wait_for("id:liuyao-result-card >> text:子月 甲午日 · 旬空 辰巳")?;
    for index in 1..=6 {
        app.wait_for(&format!("id:liuyao-line-{index}"))?;
    }
    app.wait_for("id:liuyao-line-1 >> text:初爻")?;
    app.wait_for("id:liuyao-line-1 >> text:青龙")?;
    app.wait_for("id:liuyao-line-1 >> text:妻财")?;
    app.wait_for("id:liuyao-line-1 >> text:甲子")?;
    app.wait_for("id:liuyao-line-3 >> text:动")?;
    assert_eq!(app.screen().count("id:liuyao-result-card >> text:世")?, 1);
    assert_eq!(app.screen().count("id:liuyao-result-card >> text:应")?, 1);
    // The cast lands in the ledger, frozen.
    app.wait_for("id:life-readings >> text:虚构：下周小组分享是否换成案例拆解")?;

    // Append-only revisits on the demo reading.
    let claim = "text:/^问「本月排班系统灰度推进节奏」得 地天泰 之 地泽临/";
    app.wait_for(&format!("id:life-reading-rd_demo_1 >> {claim}"))?;
    assert!(!app.screen().matches("id:reading-rd_demo_1-revisits")?);
    app.press("id:reading-rd_demo_1-revisit-toggle")?;
    app.wait_for("id:reading-rd_demo_1-revisit-form")?;
    app.press("id:reading-rd_demo_1-revisit-feeling-not_yet")?;
    app.type_text(
        "id:reading-rd_demo_1-revisit-input",
        "虚构：跨组沟通还没开始",
    )?;
    app.press("id:reading-rd_demo_1-revisit-submit")?;
    app.wait_for("id:reading-rd_demo_1-revisits >> text:虚构：跨组沟通还没开始")?;
    app.wait_for("id:reading-rd_demo_1-revisits >> text:未显")?;
    app.wait_for_gone("id:reading-rd_demo_1-revisit-form", GONE)?;

    app.press("id:reading-rd_demo_1-revisit-toggle")?;
    app.type_text("id:reading-rd_demo_1-revisit-input", "虚构：周五沟通很顺")?;
    app.press("id:reading-rd_demo_1-revisit-submit")?;
    app.wait_for("id:reading-rd_demo_1-revisits >> text:虚构：周五沟通很顺")?;
    // Both entries stay; the frozen claim and look-for read exactly as before.
    app.wait_for("id:reading-rd_demo_1-revisits >> text:虚构：跨组沟通还没开始")?;
    assert_eq!(
        app.screen()
            .count("id:reading-rd_demo_1-revisits >> text:/^虚构：/")?,
        2
    );
    app.wait_for("id:reading-rd_demo_1-revisits >> text:应验")?;
    app.wait_for(&format!("id:life-reading-rd_demo_1 >> {claim}"))?;
    app.wait_for("id:life-reading-rd_demo_1 >> text:留意一周内跨团队接口沟通是否顺畅")?;

    // 多视角互参: divergences and blind spots shown alongside agreements and suggestion.
    app.wait_for("id:life-crosscheck-xc_demo_1 >> text:排期紧与留足观测窗口之间有张力")?;
    app.wait_for("id:life-crosscheck-xc_demo_1 >> text:需先验证回滚脚本耗时")?;
    app.wait_for("id:life-crosscheck-xc_demo_1 >> text:事实与本人体感都支持先小步验证")?;
    app.wait_for("id:life-crosscheck-xc_demo_1 >> text:先演练回滚，再按 10% 放量")?;
    app.press("id:crosscheck-xc_demo_1-revisit-toggle")?;
    app.type_text(
        "id:crosscheck-xc_demo_1-revisit-input",
        "虚构：回滚演练比预想快",
    )?;
    app.press("id:crosscheck-xc_demo_1-revisit-submit")?;
    app.wait_for("id:crosscheck-xc_demo_1-revisits >> text:虚构：回滚演练比预想快")?;
    app.wait_for("id:life-crosscheck-xc_demo_1 >> text:排期紧与留足观测窗口之间有张力")?;
    Ok(())
}

#[test]
fn aware_ring_writes_outlooks_revisits_an_item_and_files_a_review() -> Result<(), String> {
    let mut app = start();
    open_ring(&mut app, "aware")?;
    app.wait_for("id:life-outlooks >> text:分寸：日 ≤ 1 条 · 周 / 月 ≤ 3 条")?;

    // A day outlook.
    assert!(!app.screen().enabled("id:outlook-create-btn")?);
    app.press("id:outlook-horizon-day")?;
    app.type_text("id:outlook-period-input", "2026-12-16")?;
    app.type_text("id:outlook-item-input", "虚构：上午只推进一件最要紧的事")?;
    app.type_text("id:outlook-lookfor-input", "午饭前是否做完")?;
    assert!(app.screen().enabled("id:outlook-create-btn")?);
    app.press("id:outlook-create-btn")?;
    app.wait_for("id:life-outlooks >> text:虚构：上午只推进一件最要紧的事")?;
    app.wait_for("id:life-outlooks >> text:留意：午饭前是否做完")?;
    app.wait_for("id:life-outlooks >> text:2026-12-16")?;

    // A week outlook.
    app.press("id:outlook-horizon-week")?;
    app.type_text("id:outlook-period-input", "2026-W51")?;
    app.type_text("id:outlook-intention-input", "虚构：慢一点，留白多一点")?;
    app.type_text("id:outlook-item-input", "虚构：每天留出半小时不排会")?;
    app.press("id:outlook-create-btn")?;
    app.wait_for("id:life-outlooks >> text:虚构：每天留出半小时不排会")?;
    app.wait_for("id:life-outlooks >> text:虚构：慢一点，留白多一点")?;

    // Revisit the demo week's first item: the item text stays, the revisit is appended.
    app.wait_for(
        "id:life-outlook-ol_demo_1-item-0 >> text:周三前完成接口冻结，新需求统一放进下周池",
    )?;
    app.press("id:outlook-ol_demo_1-0-revisit-toggle")?;
    app.press("id:outlook-ol_demo_1-0-revisit-feeling-neutral")?;
    app.type_text(
        "id:outlook-ol_demo_1-0-revisit-input",
        "虚构：周三守住了一半",
    )?;
    app.press("id:outlook-ol_demo_1-0-revisit-submit")?;
    app.wait_for("id:outlook-ol_demo_1-0-revisits >> text:虚构：周三守住了一半")?;
    app.wait_for("id:outlook-ol_demo_1-0-revisits >> text:一般")?;
    app.wait_for(
        "id:life-outlook-ol_demo_1-item-0 >> text:周三前完成接口冻结，新需求统一放进下周池",
    )?;

    // 个人复盘: the owner's own words, filed as 已落档.
    app.wait_for("id:life-review-pr_demo_1 >> text:周 · 2026-W49")?;
    app.wait_for("id:life-review-pr_demo_1 >> text:已落档")?;
    assert!(!app.screen().enabled("id:review-submit-btn")?);
    app.type_text("id:review-period-input", "2026-W50")?;
    app.type_text(
        "id:review-reflection-input",
        "虚构：少开一个会，晚上睡得更早",
    )?;
    app.press("id:review-submit-btn")?;
    app.wait_for("id:life-review-list >> text:周 · 2026-W50")?;
    app.wait_for("id:life-review-list >> text:虚构：少开一个会，晚上睡得更早")?;
    assert_eq!(app.screen().count("id:life-review-list >> text:已落档")?, 2);
    Ok(())
}

#[test]
fn change_ring_sees_off_a_habit_after_three_owner_first_noticings() -> Result<(), String> {
    let mut app = start();
    open_ring(&mut app, "change")?;

    app.wait_for("id:life-noticing-mirror >> text:近 30 天有 4 / 5 条是你先看见的")?;
    app.wait_for("id:life-rest-nourish >> text:午后散步 20 分钟不带手机")?;
    app.wait_for("id:self-item-si_demo_drain_1 >> text:耗")?;
    app.wait_for("id:self-item-si_demo_nourish_1 >> text:养")?;
    app.wait_for("id:self-item-si_demo_drain_1 >> text:本人先看见 2 · AI 提及 1")?;

    // A new habit lands on top as 已认可.
    app.press("id:self-item-kind-habit")?;
    app.press("id:self-item-polarity-drain")?;
    app.type_text("id:self-item-title-input", "虚构：睡前刷手机超过半小时")?;
    app.type_text("id:self-item-detail-input", "虚构：23 点后容易停不下来")?;
    app.press("id:self-item-save-btn")?;
    app.wait_for("id:life-self-item-list >> text:虚构：睡前刷手机超过半小时")?;
    app.wait_for("id:life-self-item-list >> text:本人先看见 0 · AI 提及 0")?;

    // Three times the owner saw it first: 送一程.
    let mine = "id:life-self-item-list >> text:我先看见 >> nth=0";
    app.press(mine)?;
    app.wait_for("id:life-self-item-list >> text:本人先看见 1 · AI 提及 0")?;
    app.wait_for("id:life-noticing-mirror >> text:近 30 天有 5 / 6 条是你先看见的")?;
    app.press(mine)?;
    app.wait_for("id:life-self-item-list >> text:本人先看见 2 · AI 提及 0")?;
    assert!(
        !app.screen()
            .matches("id:life-self-item-list >> text:送一程")?
    );
    app.press(mine)?;
    app.wait_for("id:life-self-item-list >> text:本人先看见 3 · AI 提及 0")?;
    app.wait_for("id:life-self-item-list >> text:送一程")?;
    app.wait_for("id:life-noticing-mirror >> text:近 30 天有 7 / 8 条是你先看见的")?;

    // An AI-first noticing on the demo habit counts, but is only a mirror.
    app.press("id:noticing-agent-si_demo_drain_1")?;
    app.wait_for("id:self-item-si_demo_drain_1 >> text:本人先看见 2 · AI 提及 2")?;
    app.wait_for("id:life-noticing-mirror >> text:近 30 天有 7 / 9 条是你先看见的")?;

    // Status actions: 放下, then 恢复.
    app.press("id:self-item-drop-si_demo_drain_1")?;
    app.wait_for("id:self-item-status-si_demo_drain_1 >> text:已放下")?;
    app.wait_for_gone("id:noticing-owner-si_demo_drain_1", GONE)?;
    app.press("id:self-item-restore-si_demo_drain_1")?;
    app.wait_for("id:self-item-status-si_demo_drain_1 >> text:已认可")?;
    app.wait_for("id:noticing-owner-si_demo_drain_1")?;
    Ok(())
}

#[test]
fn quick_note_sheet_opens_from_the_sidebar_and_shortcut_and_leaves_nothing_behind()
-> Result<(), String> {
    let mut app = start();

    // Sidebar trigger → type → 记下: the sheet closes.
    assert!(!app.screen().matches("id:quick-note-modal")?);
    app.press("id:nav-quick-note")?;
    app.wait_for("id:quick-note-modal")?;
    assert!(!app.screen().enabled("id:quick-note-submit")?);
    app.type_text("id:quick-note-input", "虚构：明早先回复样例供应商")?;
    assert!(app.screen().enabled("id:quick-note-submit")?);
    app.press("id:quick-note-submit")?;
    app.wait_for_gone("id:quick-note-modal", GONE)?;

    // `⌘⇧N` reopens it empty; Enter submits.
    app.press_key("mod+shift+n")?;
    app.wait_for("id:quick-note-modal")?;
    assert_eq!(
        app.screen()
            .input_text("id:quick-note-input")?
            .unwrap_or_default(),
        ""
    );
    app.type_text("id:quick-note-input", "虚构：周末带一本书去公园")?;
    app.submit("id:quick-note-input")?;
    app.wait_for_gone("id:quick-note-modal", GONE)?;

    // `Esc` closes the sheet before anything under it (Settings stays open) and drops the draft.
    app.press("id:nav-settings")?;
    app.wait_for("id:settings-view")?;
    app.press_key("mod+shift+n")?;
    app.wait_for("id:quick-note-modal")?;
    app.type_text("id:quick-note-input", "虚构：这一句不记")?;
    app.press_key("Escape")?;
    app.wait_for_gone("id:quick-note-modal", GONE)?;
    assert!(app.screen().matches("id:settings-view")?);
    app.press_key("mod+shift+n")?;
    app.wait_for("id:quick-note-modal")?;
    assert_eq!(
        app.screen()
            .input_text("id:quick-note-input")?
            .unwrap_or_default(),
        ""
    );
    app.press("id:quick-note-cancel")?;
    app.wait_for_gone("id:quick-note-modal", GONE)?;

    // Both kept notes are in 读's list; the dropped one is nowhere.
    open_ring(&mut app, "read")?;
    app.wait_for("id:life-note-list >> text:虚构：明早先回复样例供应商")?;
    app.wait_for("id:life-note-list >> text:虚构：周末带一本书去公园")?;
    assert!(!app.screen().matches("text:虚构：这一句不记")?);
    Ok(())
}

#[test]
fn five_rings_dialogue_button_jumps_to_main_chat_with_prefilled_starter() -> Result<(), String> {
    let mut app = start();
    open_ring(&mut app, "aware")?;
    app.wait_for("id:life-dialogue-bar-aware")?;
    app.press("id:life-chat-aware")?;
    app.wait_for("id:composer-input")?;
    let draft = app
        .screen()
        .input_text("id:composer-input")?
        .unwrap_or_default();
    assert!(
        draft.contains("复盘") && draft.contains("前瞻"),
        "expected dialogue starter in main chat composer, got: {draft:?}"
    );
    Ok(())
}
