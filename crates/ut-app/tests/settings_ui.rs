//! Headless flows for the T3 Code-style Settings workspace (rail + search, preferences, sources,
//! archive, diagnostics), its sidebar / `⌘,` / `Esc` wiring, the send-key preference in the
//! composer, and the mobile `连接 · 偏好` sub-tab.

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
    dir: tempfile::TempDir,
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

fn start(os: Os, backend: KeystoreBackend, viewport: Size<Points>, ready: &str) -> TestApp {
    let _guard = STARTUP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ut_app::disable_os_browser_spawn_for_tests();
    let dir = tempfile::TempDir::new().expect("temp profile dir");
    let slot = Mutex::new(Some(ut_app::StartupBackend {
        profile_store: Some(PairedProfileStore::new(dir.path())),
        keystore: DeviceKeyStore::new_mock(backend),
    }));
    ut_app::set_startup_provider_for_tests(move || {
        slot.lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .expect("test startup provider must be consumed once per Headless::start")
    });
    let mut app = Headless::start(EngineConfig {
        viewport,
        environment: Environment {
            os,
            ..Environment::default()
        },
        ..EngineConfig::new(Root::of::<ut_app::App>())
    })
    .expect("headless engine should start");
    app.wait_for(ready).expect("first screen should render");
    ut_app::clear_startup_provider_for_tests();
    TestApp { dir, app }
}

fn start_desktop() -> TestApp {
    start(
        Os::default(),
        KeystoreBackend::MacOsKeychain,
        Size::new(Points(1360.0), Points(840.0)),
        "港口排班助手",
    )
}

/// Opens Settings from the sidebar footer and jumps to `section` (`settings-nav-*` id suffix).
fn open_settings_at(app: &mut TestApp, section: &str) -> Result<(), String> {
    app.press("id:nav-settings")?;
    app.wait_for("id:settings-view")?;
    app.press(&format!("id:settings-nav-{section}"))?;
    Ok(())
}

fn saved_preferences(app: &TestApp) -> String {
    std::fs::read_to_string(app.dir.path().join("preferences.json")).unwrap_or_default()
}

#[test]
fn settings_opens_from_sidebar_and_cmd_comma_and_closes_with_esc_and_back() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:nav-main-chat")?;
    app.wait_for("id:composer-input")?;

    // Sidebar `设置` lands on 通用 with the four rail groups.
    app.press("id:nav-settings")?;
    app.wait_for("id:settings-view")?;
    app.wait_for("id:settings-title >> text:通用")?;
    assert!(app.screen().selected("id:settings-nav-general")?);
    assert!(app.screen().selected("id:nav-settings")?);
    for group in ["偏好设置", "智能体与协作", "数据源与连接", "系统"] {
        app.wait_for(&format!("id:settings-rail >> text:{group}"))?;
    }

    // `Esc` goes back to the page that was open (main chat).
    app.press_key("Escape")?;
    assert!(!app.screen().matches("id:settings-view")?);
    app.wait_for("id:composer-input")?;

    // `⌘,` toggles: reopens on the last section, then closes again.
    app.press_key("mod+,")?;
    app.wait_for("id:settings-view")?;
    app.press("id:settings-nav-appearance")?;
    app.wait_for("id:settings-title >> text:外观")?;
    app.press_key("mod+,")?;
    assert!(!app.screen().matches("id:settings-view")?);
    app.press_key("mod+,")?;
    app.wait_for("id:settings-title >> text:外观")?;

    // The rail's back button closes too.
    app.press("id:settings-back-btn")?;
    assert!(!app.screen().matches("id:settings-view")?);
    app.wait_for("id:composer-input")?;
    Ok(())
}

#[test]
fn settings_search_filters_the_rail_live_and_enter_jumps_to_the_first_match() -> Result<(), String>
{
    let mut app = start_desktop();
    app.press("id:nav-settings")?;
    app.wait_for("id:settings-view")?;

    app.type_text("id:settings-search-input", "深色")?;
    app.wait_for("id:settings-nav-appearance")?;
    assert!(!app.screen().matches("id:settings-nav-sources")?);
    assert!(!app.screen().matches("id:settings-nav-general")?);

    app.clear("id:settings-search-input")?;
    app.type_text("id:settings-search-input", "同步")?;
    app.wait_for("id:settings-nav-sources")?;
    assert!(!app.screen().matches("id:settings-nav-appearance")?);

    app.clear("id:settings-search-input")?;
    app.type_text("id:settings-search-input", "zzzz-nothing")?;
    app.wait_for("id:settings-search-empty")?;

    app.clear("id:settings-search-input")?;
    app.type_text("id:settings-search-input", "归档")?;
    app.submit("id:settings-search-input")?;
    app.wait_for("id:settings-title >> text:已归档")?;

    app.clear("id:settings-search-input")?;
    app.wait_for("id:settings-nav-general")?;
    app.wait_for("id:settings-nav-diagnostics")?;
    Ok(())
}

#[test]
fn preferences_switch_live_persist_and_restore_defaults() -> Result<(), String> {
    let mut app = start_desktop();
    open_settings_at(&mut app, "general")?;

    // Nothing changed yet: reset is disabled and carries no count.
    assert!(!app.screen().enabled("id:settings-reset-btn")?);
    assert!(!app.screen().matches("id:settings-reset-count")?);

    // 通用: restore-route switch and notification mode.
    assert!(app.screen().selected("id:settings-restore-route-toggle")?);
    app.press("id:settings-restore-route-toggle")?;
    assert!(!app.screen().selected("id:settings-restore-route-toggle")?);
    app.press("id:settings-notification-sound")?;
    assert!(app.screen().selected("id:settings-notification-sound")?);
    app.wait_for("id:settings-reset-count >> text:已改 2 项")?;
    assert!(saved_preferences(&app).contains("\"notification_mode\": \"sound\""));

    // 时区 picker.
    app.press("id:settings-timezone-select")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[UTC+9 东九区]")?;
    app.wait_for("id:settings-timezone-select >> text:UTC+9 东九区")?;

    // 外观: dark switches the shell at once (the sidebar toggle now offers the day theme).
    app.press("id:settings-nav-appearance")?;
    app.wait_for("id:settings-appearance-preview")?;
    app.press("id:settings-theme-dark")?;
    assert!(app.screen().selected("id:settings-theme-dark")?);
    app.wait_for("label:切换日间模式")?;
    app.press("id:settings-font-scale-comfortable")?;
    assert!(
        app.screen()
            .selected("id:settings-font-scale-comfortable")?
    );
    app.wait_for("id:settings-reset-count >> text:已改 5 项")?;

    // 对话与输入: the two switches and the default thinking picker.
    app.press("id:settings-nav-chat")?;
    assert!(app.screen().selected("id:settings-auto-inspector-toggle")?);
    app.press("id:settings-auto-inspector-toggle")?;
    assert!(!app.screen().selected("id:settings-auto-inspector-toggle")?);
    app.press("id:settings-code-files-toggle")?;
    assert!(app.screen().selected("id:settings-code-files-toggle")?);
    app.press("id:settings-default-agent-select")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[Claude Haiku 5.5]")?;
    app.wait_for("id:settings-default-agent-select >> text:Claude Haiku 5.5")?;
    app.press("id:settings-default-thinking-select")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[思考 · 极限]")?;
    app.wait_for("id:settings-default-thinking-select >> text:思考 · 极限")?;
    app.wait_for("id:settings-reset-count >> text:已改 9 项")?;
    let saved = saved_preferences(&app);
    assert!(saved.contains("\"theme_mode\": \"dark\""), "{saved}");
    assert!(saved.contains("claude-haiku-5-5"), "{saved}");

    // `恢复默认设置` asks for explicit confirmation, then puts everything back including the theme.
    assert!(app.screen().enabled("id:settings-reset-btn")?);
    app.press("id:settings-reset-btn")?;
    app.wait_for("id:settings-reset-confirm-btn")?;
    app.press("id:settings-reset-confirm-btn")?;
    app.wait_for("text:已恢复本机默认设置")?;
    assert!(!app.screen().matches("id:settings-reset-count")?);
    assert!(!app.screen().enabled("id:settings-reset-btn")?);
    assert!(app.screen().selected("id:settings-auto-inspector-toggle")?);
    assert!(!app.screen().selected("id:settings-code-files-toggle")?);
    app.wait_for("id:settings-default-agent-select >> text:默认（跟随角色）")?;
    app.press("id:settings-nav-appearance")?;
    assert!(app.screen().selected("id:settings-theme-system")?);
    assert!(app.screen().selected("id:settings-font-scale-default")?);
    // The live sidebar theme button must reflect the restored System (light in headless) appearance,
    // not remain stuck on the prior Dark toggle state.
    app.wait_for("label:切换夜间模式")?;
    assert!(saved_preferences(&app).contains("\"theme_mode\": \"system\""));
    Ok(())
}

#[test]
fn cmd_enter_send_shortcut_turns_enter_into_a_newline_and_mod_enter_sends() -> Result<(), String> {
    let mut app = start_desktop();
    open_settings_at(&mut app, "chat")?;
    app.wait_for("text:Enter 发送 · Shift+Enter 换行")?;
    app.press("id:settings-send-shortcut-cmd_enter")?;
    assert!(
        app.screen()
            .selected("id:settings-send-shortcut-cmd_enter")?
    );
    app.wait_for("text:⌘Enter 发送 · Enter 换行")?;
    app.press_key("Escape")?;

    app.press("id:nav-main-chat")?;
    app.type_text("id:composer-input", "第一行")?;
    // Enter now breaks the line instead of sending.
    app.submit("id:composer-input")?;
    let draft = app
        .screen()
        .input_text("id:composer-input")?
        .unwrap_or_default();
    assert!(draft.starts_with("第一行"), "draft: {draft:?}");
    assert!(!app.screen().shows("已收到：「第一行"));

    // ⌘Enter / Ctrl+Enter sends.
    app.press_key("mod+enter")?;
    app.wait_for("text:/已收到：「第一行/")?;
    assert_eq!(app.screen().input_text("id:composer-input")?, Some(""));
    Ok(())
}

#[test]
fn sources_section_shows_per_source_status_and_syncs_on_demand() -> Result<(), String> {
    let mut app = start_desktop();
    open_settings_at(&mut app, "sources")?;
    app.wait_for("id:settings-title >> text:外部数据源")?;
    app.wait_for("id:sources-summary >> text:已启用 2 个数据源 · 全部正常")?;
    app.wait_for("id:source-row-mail-demo_work >> text:邮件 · 工作邮箱")?;
    app.wait_for("id:source-row-mail-demo_work >> text:/每 5 分钟 · 上次 \\d\\d:\\d\\d/")?;
    app.wait_for("id:source-row-git >> text:/累计写入 120/")?;
    assert!(!app.screen().matches("id:sources-empty")?);

    app.press("id:sources-sync-btn")?;
    app.wait_for("text:/外部数据源同步完成|外部数据源已是最新/")?;
    assert!(app.screen().enabled("id:sources-sync-btn")?);
    app.wait_for("id:sources-sync-btn >> text:立即同步")?;

    app.press("id:source-sync-git")?;
    app.wait_for("text:/外部数据源同步完成|外部数据源已是最新/")?;
    app.press("id:sources-refresh-btn")?;
    app.wait_for("id:source-row-git")?;
    Ok(())
}

#[test]
fn archived_section_restores_an_archived_thread_to_the_sidebar() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:open-cmdk-btn")?;
    app.wait_for("id:cmdk-overlay")?;
    app.type_text("id:cmdk-input", "修复夜班")?;
    app.press("id:cmdk-item-thread-th_harbor_sched")?;
    app.wait_for("id:thread-archive-btn")?;
    app.press("id:thread-archive-btn")?;
    app.wait_for("id:project-dossier")?;
    assert!(!app.screen().matches("id:sidebar-thread-th_harbor_sched")?);

    open_settings_at(&mut app, "archived")?;
    app.wait_for("id:settings-archived")?;
    app.wait_for("id:archived-projects-empty")?;
    app.wait_for("id:archived-thread-th_harbor_sched")?;
    app.wait_for("id:archived-thread-th_harbor_sched >> text:/港口排班助手 · 最近活动/")?;
    app.press("id:archived-refresh-btn")?;
    app.wait_for("id:archived-thread-th_harbor_sched")?;

    app.press("id:archived-thread-restore-th_harbor_sched")?;
    app.wait_for("已恢复线程")?;
    app.wait_for("id:archived-threads-empty")?;
    app.wait_for("id:sidebar-thread-th_harbor_sched")?;
    Ok(())
}

#[test]
fn diagnostics_section_summarizes_the_hub_and_copies_a_secret_free_summary() -> Result<(), String> {
    let mut app = start_desktop();
    open_settings_at(&mut app, "diagnostics")?;
    app.wait_for("id:settings-diagnostics")?;
    app.wait_for("id:diagnostics-stats >> text:v0.30.0-demo")?;
    app.wait_for("id:diagnostics-rows >> text:/协议 v1 · 数据结构 v11/")?;
    app.wait_for("id:diagnostics-rows >> text:Asia/Shanghai")?;
    app.wait_for("id:diagnostics-rows >> text:256 KB")?;
    app.wait_for("id:diagnostics-rows >> text:/512 KB/")?;
    app.wait_for("id:diagnostics-rows >> text:connected (demo)")?;
    app.press("id:diagnostics-refresh-btn")?;

    app.press("id:diagnostics-copy-btn")?;
    let copied = app.screen().clipboard().unwrap_or_default().to_owned();
    assert!(copied.starts_with("UnTread Desktop v"), "{copied}");
    assert!(copied.contains("Hub: v0.30.0-demo"), "{copied}");
    app.wait_for("text:已复制诊断摘要")?;

    app.press("id:diagnostics-version-badge")?;
    let copied = app.screen().clipboard().unwrap_or_default().to_owned();
    assert!(copied.starts_with('v'), "{copied}");
    Ok(())
}

#[test]
fn seat_rules_pairing_skills_and_keybindings_sections_render_without_jargon() -> Result<(), String>
{
    let mut app = start_desktop();
    app.press("id:nav-main-chat")?;

    // The seat capsule opens Settings → 席位与健康.
    app.press("id:nav-seat")?;
    app.wait_for("id:settings-title >> text:席位与健康")?;
    assert!(app.screen().selected("id:settings-nav-seat")?);
    assert!(app.screen().selected("id:nav-seat")?);
    app.wait_for("text:/当前在首选机器（Mac）/")?;
    app.wait_for("text:组件运行状态")?;
    assert!(!app.screen().shows("epoch"));
    assert!(!app.screen().shows("12 §4.5"));

    app.press("id:settings-nav-rules")?;
    app.wait_for("id:settings-rules")?;
    app.wait_for("id:rule-role-main")?;

    app.press("id:settings-nav-pairing")?;
    app.wait_for("id:pair-invite-btn")?;
    app.wait_for("text:本机身份与主端连接")?;
    assert!(!app.screen().shows("G5"));

    app.press("id:settings-nav-keybindings")?;
    app.wait_for("id:settings-keybindings")?;
    app.wait_for("text:命令面板与全局检索")?;
    app.wait_for("text:打开 / 关闭设置")?;
    for cat in ["导航", "对话与输入", "系统"] {
        app.wait_for(&format!("id:settings-shortcuts-{cat}"))?;
    }

    // Skills: `使用` leaves Settings for the composer it fills.
    app.press("id:settings-nav-skills")?;
    app.wait_for("id:skill-row-weekly-report")?;
    app.press("id:skill-use-weekly-report")?;
    assert!(!app.screen().matches("id:settings-view")?);
    assert_eq!(
        app.screen().input_text("id:composer-input")?,
        Some("/weekly-report ")
    );
    Ok(())
}

#[test]
fn keybindings_show_platform_keys() -> Result<(), String> {
    let mut mac = start(
        Os::MacOs,
        KeystoreBackend::MacOsKeychain,
        Size::new(Points(1360.0), Points(840.0)),
        "港口排班助手",
    );
    open_settings_at(&mut mac, "keybindings")?;
    app_shows_keycap(&mut mac, "⌘")?;

    let mut other = start(
        Os::Linux,
        KeystoreBackend::MacOsKeychain,
        Size::new(Points(1360.0), Points(840.0)),
        "港口排班助手",
    );
    open_settings_at(&mut other, "keybindings")?;
    app_shows_keycap(&mut other, "Ctrl")?;
    Ok(())
}

fn app_shows_keycap(app: &mut TestApp, key: &str) -> Result<(), String> {
    app.wait_for(&format!("id:settings-shortcut-0 >> text:{key}"))
}

#[test]
fn sidebar_knowledge_row_opens_the_knowledge_route() -> Result<(), String> {
    let mut app = start_desktop();
    assert!(!app.screen().selected("id:nav-knowledge")?);
    app.press("id:nav-knowledge")?;
    assert!(app.screen().selected("id:nav-knowledge")?);
    assert!(!app.screen().selected("id:nav-today")?);
    Ok(())
}

#[test]
fn create_project_submit_explains_why_it_is_disabled() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:add-project-btn")?;
    app.wait_for("id:create-project-modal")?;
    assert!(!app.screen().enabled("id:create-project-submit-btn")?);
    app.wait_for("id:create-project-submit-hint >> text:填写项目名称，或选择一个已有目录")?;
    app.type_text("id:create-project-name-input", "演示条线")?;
    assert!(app.screen().enabled("id:create-project-submit-btn")?);
    assert!(!app.screen().matches("id:create-project-submit-hint")?);

    // A new group with no name blocks it again, and says so.
    app.press("id:create-project-group-select")?;
    app.wait_for("role:option[新建分组…]")?;
    app.press("role:option[新建分组…]")?;
    app.wait_for("id:create-project-submit-hint >> text:请输入新分组名称")?;
    assert!(!app.screen().enabled("id:create-project-submit-btn")?);
    app.type_text("id:create-project-new-group-input", "演示分组")?;
    assert!(app.screen().enabled("id:create-project-submit-btn")?);
    Ok(())
}

#[test]
fn mobile_connect_tab_offers_theme_send_key_and_sources_sync() -> Result<(), String> {
    let mut app = start(
        Os::Android,
        KeystoreBackend::AndroidHardwareKeystore,
        Size::new(Points(390.0), Points(844.0)),
        "id:mobile-shell",
    );
    app.press("id:mobile-tab-connect")?;
    app.wait_for("id:mobile-connect-view")?;
    app.press("id:mobile-connect-prefs")?;
    app.wait_for("id:mobile-prefs-panel")?;

    app.press("id:mobile-prefs-theme-dark")?;
    assert!(app.screen().selected("id:mobile-prefs-theme-dark")?);
    app.press("id:mobile-prefs-send-cmd_enter")?;
    assert!(app.screen().selected("id:mobile-prefs-send-cmd_enter")?);
    app.wait_for("text:回车换行，点发送按钮发出")?;
    app.wait_for("text:/2 个数据源 · 全部正常/")?;

    app.press("id:mobile-prefs-sync-btn")?;
    app.wait_for("text:/外部数据源同步完成|外部数据源已是最新/")?;
    let saved = saved_preferences(&app);
    assert!(
        saved.contains("\"send_shortcut\": \"cmd_enter\""),
        "{saved}"
    );
    Ok(())
}

// ---------------------------------------------------------------- 主端热生效设置

#[test]
fn settings_search_finds_feishu_and_jobs_sections() -> Result<(), String> {
    let mut app = start_desktop();
    app.press("id:nav-settings")?;
    app.wait_for("id:settings-view")?;
    app.type_text("id:settings-search-input", "静音")?;
    app.wait_for("id:settings-nav-feishu")?;
    assert!(!app.screen().matches("id:settings-nav-jobs")?);
    app.clear("id:settings-search-input")?;
    app.type_text("id:settings-search-input", "早报")?;
    app.submit("id:settings-search-input")?;
    app.wait_for("id:settings-title >> text:定时任务")?;
    Ok(())
}

#[test]
fn feishu_section_shows_observer_status_and_hot_saves_observe_mute_bot_and_triage()
-> Result<(), String> {
    let mut app = start_desktop();
    open_settings_at(&mut app, "feishu")?;
    app.wait_for("id:settings-title >> text:飞书与分拣")?;
    app.wait_for("id:feishu-observer-headline >> text:观察者运行正常")?;
    app.wait_for("id:feishu-observer-meta >> text:/拉取 18 · 新增 4 · 补全群名 3/")?;
    assert!(!app.screen().matches("id:feishu-uat-expired")?);
    assert!(app.screen().selected("id:feishu-observe-groups-toggle")?);
    assert!(app.screen().selected("id:feishu-interval-120")?);

    // 他人私聊观察 is off by default; switching it on saves to the hub at once.
    assert!(!app.screen().selected("id:feishu-observe-dm-toggle")?);
    app.press("id:feishu-observe-dm-toggle")?;
    app.wait_for("text:设置已保存并立即生效")?;
    assert!(app.screen().selected("id:feishu-observe-dm-toggle")?);
    app.press("id:feishu-interval-300")?;
    assert!(app.screen().selected("id:feishu-interval-300")?);
    assert!(!app.screen().selected("id:feishu-interval-120")?);

    // One-click mute and unmute known chats; the chip list follows live.
    app.wait_for("id:feishu-chat-港湾交付群 >> text:群聊")?;
    app.wait_for("id:feishu-chat-toggle-港湾交付群 >> text:静音")?;
    app.press("id:feishu-chat-toggle-港湾交付群")?;
    app.wait_for("id:feishu-chat-toggle-港湾交付群 >> text:取消静音")?;
    app.wait_for("id:feishu-mute-chip-港湾交付群 >> text:港湾交付群")?;
    app.wait_for("id:feishu-chat-toggle-闲聊测试群 >> text:取消静音")?;
    app.press("id:feishu-chat-toggle-闲聊测试群")?;
    app.wait_for("id:feishu-chat-toggle-闲聊测试群 >> text:静音")?;
    assert!(!app.screen().matches("id:feishu-mute-chip-闲聊测试群")?);

    // Mute by name, then drop the chip again.
    assert!(!app.screen().enabled("id:feishu-mute-add-btn")?);
    app.type_text("id:feishu-mute-input", "周末球友群")?;
    app.press("id:feishu-mute-add-btn")?;
    app.wait_for("id:feishu-mute-chip-周末球友群 >> text:周末球友群")?;
    assert_eq!(app.screen().input_text("id:feishu-mute-input")?, Some(""));
    app.press("id:feishu-mute-remove-周末球友群")?;
    assert!(!app.screen().matches("id:feishu-mute-chip-周末球友群")?);
    app.wait_for("id:feishu-mute-chip-港湾交付群")?;

    // Bot interaction: done emoji set, then cleared with an empty value.
    assert!(app.screen().selected("id:feishu-stream-toggle")?);
    assert_eq!(
        app.screen().input_text("id:feishu-ack-emoji-input")?,
        Some("OnIt")
    );
    assert!(!app.screen().enabled("id:feishu-ack-save-btn")?);
    app.type_text("id:feishu-done-emoji-input", "DONE")?;
    app.press("id:feishu-ack-save-btn")?;
    assert_eq!(
        app.screen().input_text("id:feishu-done-emoji-input")?,
        Some("DONE")
    );
    assert!(!app.screen().enabled("id:feishu-ack-save-btn")?);
    app.clear("id:feishu-done-emoji-input")?;
    app.press("id:feishu-ack-save-btn")?;
    assert_eq!(
        app.screen().input_text("id:feishu-done-emoji-input")?,
        Some("")
    );
    assert!(!app.screen().enabled("id:feishu-ack-save-btn")?);

    // Triage.
    assert!(app.screen().selected("id:triage-enabled-toggle")?);
    app.press("id:triage-enabled-toggle")?;
    assert!(!app.screen().selected("id:triage-enabled-toggle")?);
    assert!(app.screen().selected("id:triage-batch-50")?);
    app.press("id:triage-batch-100")?;
    assert!(app.screen().selected("id:triage-batch-100")?);
    app.press("id:triage-interval-120")?;
    assert!(app.screen().selected("id:triage-interval-120")?);
    assert!(!app.screen().matches("id:hub-settings-error")?);
    Ok(())
}

#[test]
fn jobs_section_toggles_and_runs_scheduled_jobs() -> Result<(), String> {
    let mut app = start_desktop();
    open_settings_at(&mut app, "jobs")?;
    app.wait_for("id:settings-title >> text:定时任务")?;
    app.wait_for("id:jobs-summary >> text:共 3 个定时任务 · 已启用 2 个")?;
    app.wait_for("id:job-row-morning_brief >> text:每天 08:30")?;
    app.wait_for("id:job-row-morning_brief >> text:执行 today_briefing · 写入 主对话")?;
    app.wait_for("id:job-times-night_cleanup >> text:已暂停 · 还没有运行过")?;
    assert!(!app.screen().matches("id:jobs-empty")?);

    assert!(app.screen().selected("id:job-toggle-morning_brief")?);
    app.press("id:job-toggle-morning_brief")?;
    app.wait_for("text:定时任务「morning_brief」已暂停")?;
    assert!(!app.screen().selected("id:job-toggle-morning_brief")?);
    app.wait_for("id:job-times-morning_brief >> text:/^已暂停 · 上次 /")?;
    app.wait_for("id:jobs-summary >> text:共 3 个定时任务 · 已启用 1 个")?;
    app.press("id:job-toggle-morning_brief")?;
    app.wait_for("text:定时任务「morning_brief」已启用")?;
    assert!(app.screen().selected("id:job-toggle-morning_brief")?);

    app.wait_for("id:job-times-weekly_review >> text:/上次 2025-11-29 /")?;
    app.press("id:job-run-weekly_review")?;
    app.wait_for("text:已触发定时任务「weekly_review」立即运行")?;
    app.wait_for("id:job-run-weekly_review >> text:立即运行")?;
    assert!(app.screen().enabled("id:job-run-weekly_review")?);
    app.wait_for("id:job-times-weekly_review >> text:/上次 2025-12-06 \\d\\d:\\d\\d$/")?;
    app.press("id:jobs-refresh-btn")?;
    app.wait_for("id:job-row-weekly_review")?;
    Ok(())
}

#[test]
fn sources_section_hot_edits_mail_git_and_plugin_settings() -> Result<(), String> {
    let mut app = start_desktop();
    open_settings_at(&mut app, "sources")?;
    app.wait_for("id:sources-config")?;
    // The sync status list stays as it was.
    app.wait_for("id:source-row-git >> text:/累计写入 120/")?;
    app.wait_for("id:sources-sync-btn >> text:立即同步")?;

    // 邮件同步.
    assert!(app.screen().selected("id:sources-mail-enabled-toggle")?);
    assert!(app.screen().selected("id:sources-mail-interval-300")?);
    assert!(app.screen().selected("id:sources-mail-max-fetch-work-30")?);
    app.press("id:sources-mail-enabled-toggle")?;
    app.wait_for("text:设置已保存并立即生效")?;
    assert!(!app.screen().selected("id:sources-mail-enabled-toggle")?);
    app.press("id:sources-mail-interval-600")?;
    assert!(app.screen().selected("id:sources-mail-interval-600")?);
    app.press("id:sources-mail-max-fetch-work-100")?;
    assert!(app.screen().selected("id:sources-mail-max-fetch-work-100")?);

    // Git 同步.
    assert!(app.screen().selected("id:sources-git-enabled-toggle")?);
    app.press("id:sources-git-enabled-toggle")?;
    assert!(!app.screen().selected("id:sources-git-enabled-toggle")?);
    app.press("id:sources-git-scan-toggle")?;
    assert!(!app.screen().selected("id:sources-git-scan-toggle")?);
    app.press("id:sources-git-lookback-14")?;
    assert!(app.screen().selected("id:sources-git-lookback-14")?);

    app.wait_for("id:sources-github-chip-example-org-harbor-web >> text:example-org/harbor-web")?;
    assert!(!app.screen().enabled("id:sources-github-add-btn")?);
    app.type_text("id:sources-github-input", "not a repo")?;
    assert!(!app.screen().enabled("id:sources-github-add-btn")?);
    app.clear("id:sources-github-input")?;
    app.type_text("id:sources-github-input", "example-org/dock-api")?;
    app.press("id:sources-github-add-btn")?;
    app.wait_for("id:sources-github-chip-example-org-dock-api >> text:example-org/dock-api")?;
    assert_eq!(app.screen().input_text("id:sources-github-input")?, Some(""));
    app.press("id:sources-github-remove-example-org-harbor-web")?;
    assert!(
        !app.screen()
            .matches("id:sources-github-chip-example-org-harbor-web")?
    );
    app.wait_for("id:sources-github-chip-example-org-dock-api")?;

    app.wait_for("id:sources-gitlab-empty")?;
    app.type_text("id:sources-gitlab-host-input", "gitlab.example.com")?;
    app.type_text("id:sources-gitlab-input", "infra/berth-plan")?;
    app.press("id:sources-gitlab-add-btn")?;
    app.wait_for(
        "id:sources-gitlab-chip-gitlab-example-com-infra-berth-plan >> text:gitlab.example.com/infra/berth-plan",
    )?;
    app.press("id:sources-gitlab-remove-gitlab-example-com-infra-berth-plan")?;
    app.wait_for("id:sources-gitlab-empty")?;

    // 只读外部插件: on/off and cadence only; command and env never shown.
    assert!(app.screen().selected("id:sources-plugin-toggle-daily-metrics")?);
    assert!(
        app.screen()
            .selected("id:sources-plugin-interval-daily-metrics-1800")?
    );
    app.press("id:sources-plugin-toggle-daily-metrics")?;
    assert!(!app.screen().selected("id:sources-plugin-toggle-daily-metrics")?);
    app.press("id:sources-plugin-interval-daily-metrics-3600")?;
    assert!(
        app.screen()
            .selected("id:sources-plugin-interval-daily-metrics-3600")?
    );
    app.wait_for("id:sources-plugins-note")?;
    assert!(!app.screen().matches("id:hub-settings-error")?);
    Ok(())
}

#[test]
fn seat_section_edits_node_parallelism_and_seat_rank_inline() -> Result<(), String> {
    let mut app = start_desktop();
    open_settings_at(&mut app, "seat")?;
    app.wait_for("id:node-settings-node-vps-fallback")?;
    assert!(
        app.screen()
            .selected("id:node-max-parallel-node-vps-fallback-2")?
    );
    assert!(app.screen().selected("id:node-seat-rank-node-vps-fallback-1")?);

    app.press("id:node-max-parallel-node-vps-fallback-4")?;
    app.wait_for("text:节点并发与席位设置已保存")?;
    assert!(
        app.screen()
            .selected("id:node-max-parallel-node-vps-fallback-4")?
    );
    // The other field is sent along unchanged.
    assert!(app.screen().selected("id:node-seat-rank-node-vps-fallback-1")?);
    app.wait_for("text:/会话 0/4/")?;

    app.press("id:node-seat-rank-node-vps-fallback-none")?;
    assert!(
        app.screen()
            .selected("id:node-seat-rank-node-vps-fallback-none")?
    );
    assert!(
        app.screen()
            .selected("id:node-max-parallel-node-vps-fallback-4")?
    );
    app.wait_for("text:在线 · 不接席位")?;
    assert!(!app.screen().matches("id:node-saving-node-vps-fallback")?);
    Ok(())
}

#[test]
fn rules_section_edits_role_bindings_and_keeps_self_roles_on_the_hub() -> Result<(), String> {
    let mut app = start_desktop();
    open_settings_at(&mut app, "rules")?;
    app.wait_for("id:rule-current-main >> text:agy")?;
    assert!(app.screen().selected("id:rule-node-main-default")?);
    assert!(!app.screen().enabled("id:rule-save-main")?);

    app.press("id:rule-agent-main")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[codex]")?;
    app.wait_for("id:rule-agent-main >> text:codex")?;
    app.type_text("id:rule-model-main", "demo-model-1")?;
    app.press("id:rule-node-main-any")?;
    assert!(app.screen().enabled("id:rule-save-main")?);
    app.press("id:rule-save-main")?;
    app.wait_for("text:角色映射已保存并立即生效")?;
    app.wait_for("id:rule-current-main >> text:codex · demo-model-1 · @any")?;
    assert!(app.screen().selected("id:rule-node-main-any")?);
    assert!(!app.screen().enabled("id:rule-save-main")?);

    // `self/`-reading roles: the node is locked to the hub, with no picker at all.
    app.wait_for("id:rule-node-lock-lens_read >> text:仅主端 hub · self/ 隐私红线")?;
    app.wait_for("id:rule-node-lock-dream >> text:仅主端 hub · self/ 隐私红线")?;
    assert!(!app.screen().matches("id:rule-node-lens_read")?);
    assert!(!app.screen().matches("id:rule-node-dream-any")?);
    assert!(!app.screen().matches("id:rule-node-lock-main")?);
    app.wait_for("id:rule-current-lens_read >> text:未绑定")?;
    assert!(!app.screen().enabled("id:rule-save-lens_read")?);
    app.press("id:rule-agent-lens_read")?;
    app.wait_for("role:listbox")?;
    assert!(!app.screen().matches("role:option[与产出方不同（交叉复核）]")?);
    app.press("role:option[claude-agent-acp]")?;
    app.press("id:rule-save-lens_read")?;
    app.wait_for("id:rule-current-lens_read >> text:claude-agent-acp · @hub")?;
    assert!(!app.screen().matches("id:rule-node-lens_read")?);

    // Only `review` offers the cross-check strategy.
    app.press("id:rule-agent-review")?;
    app.wait_for("role:option[与产出方不同（交叉复核）]")?;
    app.press("role:option[与产出方不同（交叉复核）]")?;
    app.press("id:rule-save-review")?;
    app.wait_for("id:rule-current-review >> text:/^与产出方不同：/")?;

    // Saving a custom agent clears local drafts and collapses the custom input once committed.
    app.press("id:rule-agent-title")?;
    app.wait_for("role:option[自定义…]")?;
    app.press("role:option[自定义…]")?;
    app.wait_for("id:rule-agent-custom-title")?;
    app.type_text("id:rule-agent-custom-title", "demo-custom-agent")?;
    app.press("id:rule-save-title")?;
    app.wait_for("id:rule-current-title >> text:demo-custom-agent")?;
    assert!(!app.screen().matches("id:rule-agent-custom-title")?);
    app.wait_for("id:rule-agent-title >> text:demo-custom-agent")?;
    assert!(!app.screen().enabled("id:rule-save-title")?);
    assert!(!app.screen().matches("id:hub-settings-error")?);
    Ok(())
}

#[test]
fn general_section_sets_the_hub_time_zone_apart_from_the_local_display_zone()
-> Result<(), String> {
    let mut app = start_desktop();
    open_settings_at(&mut app, "general")?;
    app.wait_for("id:settings-group-hub-runtime")?;
    app.wait_for("id:settings-hub-tz-select >> text:上海 · Asia/Shanghai")?;
    assert!(!app.screen().matches("id:settings-hub-tz-env-override")?);

    app.press("id:settings-hub-tz-select")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[东京 · Asia/Tokyo]")?;
    app.wait_for("text:设置已保存并立即生效")?;
    app.wait_for("id:settings-hub-tz-select >> text:东京 · Asia/Tokyo")?;
    // The hub zone is not a device preference: the local display zone and reset count stay.
    app.wait_for("id:settings-timezone-select >> text:UTC+8 东八区（默认）")?;
    assert!(!app.screen().matches("id:settings-reset-count")?);

    // And the local display zone moves without touching the hub's.
    app.press("id:settings-timezone-select")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[UTC-5 美东]")?;
    app.wait_for("id:settings-timezone-select >> text:UTC-5 美东")?;
    app.wait_for("id:settings-hub-tz-select >> text:东京 · Asia/Tokyo")?;

    app.press("id:settings-nav-diagnostics")?;
    app.wait_for("id:diagnostics-rows >> text:Asia/Tokyo")?;
    Ok(())
}

#[test]
fn bot_outbound_allowlist_grants_from_bot_card_only_and_manages_in_settings() -> Result<(), String> {
    let mut app = start_desktop();

    // 1. Owner send card (email to 供应商联系人): NEVER offers "发送并此后免批".
    app.press("text:以我名义发送邮件给 供应商联系人 >> nth=1")?;
    app.wait_for("id:outbox-one-click-send")?;
    assert!(!app.screen().matches("id:outbox-approve-and-allow-bot")?);
    app.press("id:inspector-close-btn")?;

    // 2. Bot send card (Feishu group 排班助手项目群): offers "发送并此后免批", which approves
    //    and adds 排班助手项目群 into the owner-managed Bot allowlist.
    app.press("text:以机器人名义发送至 排班助手项目群 >> nth=0")?;
    app.wait_for("id:outbox-one-click-send")?;
    app.wait_for("id:outbox-approve-and-allow-bot")?;
    app.press("id:outbox-approve-and-allow-bot")?;
    app.wait_for("text:已批准发送，后续以机器人名义发往此目标将免批直发")?;

    // 3. Settings search for "免批" finds 规则与权限 and displays the allowlist.
    app.press("id:nav-settings")?;
    app.wait_for("id:settings-view")?;
    app.type_text("id:settings-search-input", "免批")?;
    app.wait_for("id:settings-nav-rules")?;
    app.press("id:settings-nav-rules")?;
    app.wait_for("id:settings-bot-outbound-rules")?;
    app.wait_for("id:settings-bot-rules-list >> text:排班助手项目群")?;
    app.wait_for("id:settings-bot-rules-list >> text:巡检同步群")?;
    app.wait_for("id:settings-bot-rules-list >> text:/来自审批卡一键放宽/")?;
    assert!(!app.screen().shows("oc_"));
    assert!(!app.screen().shows("ou_"));

    // 4. Toggle the seeded demo rule OFF then back ON, then remove it.
    app.press("id:bot-rule-toggle-bot_0102030405060708")?;
    app.wait_for("text:已暂停免批，后续发往该目标恢复审批")?;
    app.wait_for("id:bot-rule-row-bot_0102030405060708 >> text:/已暂停（恢复审批）/")?;
    app.press("id:bot-rule-toggle-bot_0102030405060708")?;
    app.wait_for("text:已开启该目标的 Bot 免批直发")?;
    app.press("id:bot-rule-delete-bot_0102030405060708")?;
    app.wait_for("text:已移除该 Bot 免批规则")?;
    assert!(!app.screen().matches("id:bot-rule-row-bot_0102030405060708")?);

    // 5. Quick-add a known Feishu chat in 1 click without typing.
    app.press("text:+ 港湾交付群")?;
    app.wait_for("id:settings-bot-rules-list >> text:港湾交付群")?;

    // 6. Add a GitHub repo rule directly in Settings and verify the missing-creds guard badge.
    app.press("id:bot-rule-channel-select")?;
    app.wait_for("role:listbox")?;
    app.press("role:option[GitHub 评论]")?;
    app.type_text("id:bot-rule-target-input", "example-org/harbor-roster")?;
    app.press("id:bot-rule-add-btn")?;
    app.wait_for("text:已加入 Bot 免批白名单")?;
    app.wait_for("id:settings-bot-rules-list >> text:example-org/harbor-roster")?;
    app.wait_for("id:settings-bot-rules-list >> text:缺独立 Bot 凭证，仍需审批")?;
    Ok(())
}
