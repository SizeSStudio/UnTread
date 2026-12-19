//! T3 Code-inspired Settings workspace state, device preferences, external sources control,
//! hub diagnostics, archived projects/threads management, and S3 Knowledge Base Explorer state.

use ut_protocol::api::Command;
use ut_protocol::api::types::{DeviceId, ProjectId, RoleName};
use ut_protocol::api::views::{
    HubDiagnosticsView, HubSettingsPatch, HubSettingsView, SourcesStatusReply, ThreadStatus,
};

use crate::preferences::{
    FontScale, NotificationMode, SendShortcut, ThemeMode, UserPreferences,
};

use super::{DesktopAppState, DesktopRoute, KB_SEARCH_MIN_CHARS, PendingWriteAction, ToastTone};

/// Top-level category group in the Settings sidebar (modelled on T3 Code `settingsNavGroups`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsGroup {
    Preferences,
    Agents,
    Connections,
    System,
}

impl SettingsGroup {
    pub const ALL: [Self; 4] = [Self::Preferences, Self::Agents, Self::Connections, Self::System];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Preferences => "偏好设置",
            Self::Agents => "智能体与协作",
            Self::Connections => "数据源与连接",
            Self::System => "系统",
        }
    }
}

/// Dedicated Settings page section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    #[default]
    General,
    Appearance,
    Chat,
    Keybindings,
    Seat,
    Rules,
    Jobs,
    Skills,
    Sources,
    Feishu,
    Pairing,
    Archived,
    Diagnostics,
}

impl SettingsSection {
    pub const ALL: [Self; 13] = [
        Self::General,
        Self::Appearance,
        Self::Chat,
        Self::Keybindings,
        Self::Seat,
        Self::Rules,
        Self::Jobs,
        Self::Skills,
        Self::Sources,
        Self::Feishu,
        Self::Pairing,
        Self::Archived,
        Self::Diagnostics,
    ];

    pub const fn group(self) -> SettingsGroup {
        match self {
            Self::General | Self::Appearance | Self::Chat | Self::Keybindings => {
                SettingsGroup::Preferences
            }
            Self::Seat | Self::Rules | Self::Jobs | Self::Skills => SettingsGroup::Agents,
            Self::Sources | Self::Feishu | Self::Pairing => SettingsGroup::Connections,
            Self::Archived | Self::Diagnostics => SettingsGroup::System,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "通用",
            Self::Appearance => "外观",
            Self::Chat => "对话与输入",
            Self::Keybindings => "快捷键",
            Self::Seat => "席位与健康",
            Self::Rules => "角色与规则",
            Self::Jobs => "定时任务",
            Self::Skills => "技能与 MCP",
            Self::Sources => "外部数据源",
            Self::Feishu => "飞书与分拣",
            Self::Pairing => "配对与设备",
            Self::Archived => "已归档",
            Self::Diagnostics => "诊断与关于",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::General => "启动行为、桌面通知、本机时区与主端调度时区",
            Self::Appearance => "浅色 / 深色主题模式与文字排版密度",
            Self::Chat => "默认智能体、思考深度、发送键与右侧活页行为",
            Self::Keybindings => "全局与工作台快捷键一览",
            Self::Seat => "主代理席位、节点并发与优先级、组件运行状态",
            Self::Rules => "各角色的默认代理、模型与运行节点，改完即时生效",
            Self::Jobs => "早报、周复盘等主端定时任务的启停与立即运行",
            Self::Skills => "当前可见的本地技能包与 MCP 工具服务",
            Self::Sources => "邮件、Git 仓库与外部插件的同步状态、节奏与范围",
            Self::Feishu => "飞书消息观察、静音群聊、机器人回复与语义分拣",
            Self::Pairing => "本机设备钥匙串身份、主端连接与已配对设备管理",
            Self::Archived => "已归档的项目与历史线程，随时可一键恢复",
            Self::Diagnostics => "版本信息、数据目录、存储体积与主端运行诊断",
        }
    }

    pub const fn test_id(self) -> &'static str {
        match self {
            Self::General => "settings-nav-general",
            Self::Appearance => "settings-nav-appearance",
            Self::Chat => "settings-nav-chat",
            Self::Keybindings => "settings-nav-keybindings",
            Self::Seat => "settings-nav-seat",
            Self::Rules => "settings-nav-rules",
            Self::Jobs => "settings-nav-jobs",
            Self::Skills => "settings-nav-skills",
            Self::Sources => "settings-nav-sources",
            Self::Feishu => "settings-nav-feishu",
            Self::Pairing => "settings-nav-pairing",
            Self::Archived => "settings-nav-archived",
            Self::Diagnostics => "settings-nav-diagnostics",
        }
    }

    pub const fn search_terms(self) -> &'static [&'static str] {
        match self {
            Self::General => &[
                "通用", "启动", "恢复", "通知", "提醒", "声音", "时区", "默认", "主端时区",
                "iana", "general", "notification", "timezone", "restore",
            ],
            Self::Appearance => &[
                "外观", "主题", "深色", "浅色", "夜间", "暗黑", "跟随系统", "字号", "密度",
                "紧凑", "宽松", "theme", "dark", "light", "font", "appearance",
            ],
            Self::Chat => &[
                "对话", "输入", "发送", "回车", "enter", "cmd", "模型", "代理", "agent",
                "思考", "thinking", "活页", "代码文件", "inspector", "chat",
            ],
            Self::Keybindings => &[
                "快捷键", "热键", "键盘", "cmd+k", "cmd+,", "esc", "keybindings", "shortcut",
            ],
            Self::Seat => &[
                "席位", "节点", "健康", "探针", "主代理", "兜底", "并发", "优先级", "seat",
                "node", "health", "parallel",
            ],
            Self::Rules => &[
                "规则", "角色", "roles", "原生工具", "映射", "模型", "rules", "prompt", "model",
                "bot", "机器人", "外发", "免批", "直发", "自动发", "白名单", "放宽",
            ],
            Self::Jobs => &[
                "定时", "任务", "早报", "复盘", "调度", "计划", "立即运行", "cron", "jobs",
                "schedule", "timer",
            ],
            Self::Skills => &[
                "技能", "skill", "mcp", "插件", "工具", "skills",
            ],
            Self::Sources => &[
                "数据源", "外部源", "同步", "邮件", "邮箱", "git", "github", "gitlab", "仓库",
                "插件", "8580", "sources", "sync", "mail", "repo",
            ],
            Self::Feishu => &[
                "飞书", "观察", "私聊", "群聊", "静音", "分拣", "表情", "卡片", "流式", "机器人",
                "lark", "feishu", "triage", "mute", "observer",
            ],
            Self::Pairing => &[
                "配对", "设备", "钥匙串", "连接", "邀请", "解绑", "pairing", "device", "keychain",
            ],
            Self::Archived => &[
                "归档", "恢复", "历史", "项目", "线程", "archive", "archived", "unarchive",
            ],
            Self::Diagnostics => &[
                "诊断", "关于", "版本", "目录", "数据库", "日志", "diagnostics", "about", "version",
            ],
        }
    }

    /// Returns all sections matching `query` (case-insensitive across label, subtitle, and terms).
    pub fn search(query: &str) -> Vec<Self> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Self::ALL.to_vec();
        }
        Self::ALL
            .into_iter()
            .filter(|s| {
                s.label().to_lowercase().contains(&q)
                    || s.subtitle().to_lowercase().contains(&q)
                    || s.search_terms()
                        .iter()
                        .any(|t| t.to_lowercase().contains(&q))
            })
            .collect()
    }
}

/// One row in the Settings -> Keybindings reference table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutItem {
    pub category: &'static str,
    pub action: &'static str,
    pub keys_mac: &'static str,
    pub keys_other: &'static str,
    pub note: &'static str,
}

/// Canonical desktop keyboard shortcuts shown in Settings -> 快捷键.
pub const DESKTOP_SHORTCUTS: &[ShortcutItem] = &[
    ShortcutItem {
        category: "导航",
        action: "命令面板与全局检索",
        keys_mac: "⌘ K",
        keys_other: "Ctrl K",
        note: "快速跳转项目、线程、动作、知识库与设置",
    },
    ShortcutItem {
        category: "导航",
        action: "打开 / 关闭设置",
        keys_mac: "⌘ ,",
        keys_other: "Ctrl ,",
        note: "随时查看或调整偏好、数据源与设备",
    },
    ShortcutItem {
        category: "导航",
        action: "折叠 / 展开左侧栏",
        keys_mac: "⌘ B",
        keys_other: "Ctrl B",
        note: "专注阅读与对话时隐藏项目树",
    },
    ShortcutItem {
        category: "导航",
        action: "打开 / 收起右侧活页",
        keys_mac: "⌘ \\",
        keys_other: "Ctrl \\",
        note: "快速查看产物、文件、Diff 与协作进度",
    },
    ShortcutItem {
        category: "导航",
        action: "快捷键速查浮层",
        keys_mac: "⌘ /",
        keys_other: "Ctrl /",
        note: "随时查看全部快捷键，再按一次或 Esc 关闭",
    },
    ShortcutItem {
        category: "导航",
        action: "逐层关闭浮层或退出设置",
        keys_mac: "Esc",
        keys_other: "Esc",
        note: "按浮层层级依次关闭：速查 / 命令面板 → 弹窗 → 查找 → 活页 / 设置",
    },
    ShortcutItem {
        category: "对话与输入",
        action: "发送或实时插话",
        keys_mac: "Enter / ⌘ ↵",
        keys_other: "Enter / Ctrl ↵",
        note: "运行中直接发送即实时插话；可在「对话与输入」中切换 Enter 或 ⌘Enter",
    },
    ShortcutItem {
        category: "对话与输入",
        action: "运行中加入待发队列",
        keys_mac: "⌥ ↵",
        keys_other: "Alt ↵",
        note: "当前轮结束后自动顺序发送；支持队列内插话、停并运行、撤回与上移",
    },
    ShortcutItem {
        category: "对话与输入",
        action: "召回已发历史提示词",
        keys_mac: "↑ / ↓",
        keys_other: "↑ / ↓",
        note: "空输入框按 ↑ 依次回填本线程已发消息，按 ↓ 退回最新草稿",
    },
    ShortcutItem {
        category: "对话与输入",
        action: "对话内查找",
        keys_mac: "⌘ F",
        keys_other: "Ctrl F",
        note: "在当前线程正文与工具记录中查找、跳转并可筛选仅看匹配",
    },
    ShortcutItem {
        category: "对话与输入",
        action: "插入换行",
        keys_mac: "⇧ Enter",
        keys_other: "Shift Enter",
        note: "启用 ⌘Enter 发送时直接按 Enter 换行",
    },
    ShortcutItem {
        category: "对话与输入",
        action: "引用文件或调用技能",
        keys_mac: "@ / /",
        keys_other: "@ / /",
        note: "输入 @ 引用项目文件或知识库，输入 / 调出技能与命令",
    },
    ShortcutItem {
        category: "对话与输入",
        action: "粘贴截图或本地文件",
        keys_mac: "⌘ V",
        keys_other: "Ctrl V",
        note: "直接将剪贴板图片作为附件加入当前输入框",
    },
    ShortcutItem {
        category: "待定夺批卡",
        action: "上一张 / 下一张卡片",
        keys_mac: "K / J",
        keys_other: "K / J",
        note: "在「等你 N」页面非编辑态下快速切换待定夺卡片",
    },
    ShortcutItem {
        category: "待定夺批卡",
        action: "批准当前卡片",
        keys_mac: "A",
        keys_other: "A",
        note: "一卡一批，走完整版本与哈希预检；批完自动落焦下一张",
    },
    ShortcutItem {
        category: "待定夺批卡",
        action: "填写拒绝理由并回车拒绝",
        keys_mac: "R",
        keys_other: "R",
        note: "聚焦当前卡片拒绝理由输入框，写完原因按 Enter 确认拒绝",
    },
    ShortcutItem {
        category: "系统",
        action: "全局呼出 UnTread 窗口",
        keys_mac: "⌥ ⇧ U",
        keys_other: "Alt Shift U",
        note: "在任意应用前台一键唤回主窗口",
    },
];

/// Result limit used exclusively by the S3 Knowledge Explorer (distinguishes it from `⌘K` palette).
pub(crate) const KB_EXPLORER_SEARCH_LIMIT: u32 = 25;

/// Domain filter options in the S3 Knowledge Base Explorer (`DesktopRoute::Knowledge`).
pub const KB_DOMAIN_FILTERS: &[(&str, Option<&str>)] = &[
    ("全部", None),
    ("工作", Some("work")),
    ("个人", Some("personal")),
    ("邮件", Some("mail")),
    ("Git", Some("git")),
];

impl DesktopAppState {
    /// Opens the dedicated T3-Code-style Settings workspace at `section`.
    pub fn open_settings(&mut self, section: SettingsSection) {
        self.close_inspector();
        self.close_transcript_find();
        self.shortcuts_sheet_open = false;
        self.save_active_draft();
        self.confirming_action = None;
        self.seat_modal_open = false;
        if !matches!(self.route, DesktopRoute::Settings(_)) {
            self.route_before_settings = Some(self.route.clone());
        }
        self.settings_section = section;
        self.route = DesktopRoute::Settings(section);
        self.user_navigated_since_startup = true;
        self.hydrate_settings_section(section);
    }

    /// Switches the active category inside the Settings workspace.
    pub fn set_settings_section(&mut self, section: SettingsSection) {
        self.settings_section = section;
        if matches!(self.route, DesktopRoute::Settings(_)) {
            self.route = DesktopRoute::Settings(section);
        }
        self.hydrate_settings_section(section);
    }

    /// Closes Settings and returns to the route that was open before entering Settings.
    pub fn close_settings(&mut self) {
        if !matches!(self.route, DesktopRoute::Settings(_)) {
            return;
        }
        let target = self
            .route_before_settings
            .take()
            .unwrap_or(DesktopRoute::Today);
        self.route = target;
    }

    /// Toggles Settings (`⌘,` shortcut): opens the last visited Settings section or exits back.
    pub fn toggle_settings(&mut self) {
        if matches!(self.route, DesktopRoute::Settings(_)) {
            self.close_settings();
        } else {
            let section = self.settings_section;
            self.open_settings(section);
        }
    }

    /// Updates the live search filter in the Settings sidebar.
    pub fn set_settings_search(&mut self, query: impl Into<String>) {
        self.settings_search = query.into();
    }

    fn hydrate_settings_section(&mut self, section: SettingsSection) {
        match section {
            SettingsSection::General
            | SettingsSection::Seat
            | SettingsSection::Jobs
            | SettingsSection::Feishu => {
                self.refresh_hub_settings();
            }
            SettingsSection::Rules => {
                self.refresh_hub_settings();
                self.refresh_bot_outbound_rules();
            }
            SettingsSection::Skills => {
                self.refresh_skills();
                self.refresh_browser_mcp_status();
            }
            SettingsSection::Sources => {
                self.refresh_sources_status();
                self.refresh_hub_settings();
            }
            SettingsSection::Diagnostics => {
                self.refresh_hub_diagnostics();
                self.refresh_hub_settings();
                if self.kb_overview.is_none() {
                    let _ = self.session.query(ut_protocol::api::Query::KbOverview);
                }
            }
            SettingsSection::Archived => {
                self.refresh_archived_items();
            }
            _ => {}
        }
    }

    /// Applies `f` to device-local [`UserPreferences`], syncs derived runtime state, and persists.
    pub fn update_preferences(&mut self, f: impl FnOnce(&mut UserPreferences)) {
        f(&mut self.preferences);
        self.apply_preferences_to_runtime();
        self.persist_preferences();
    }

    pub fn set_theme_mode(&mut self, mode: ThemeMode) {
        self.update_preferences(|p| p.theme_mode = mode);
    }

    pub fn set_font_scale(&mut self, scale: FontScale) {
        self.update_preferences(|p| p.font_scale = scale);
    }

    pub fn set_send_shortcut(&mut self, shortcut: SendShortcut) {
        self.update_preferences(|p| p.send_shortcut = shortcut);
    }

    pub fn set_notification_mode(&mut self, mode: NotificationMode) {
        self.update_preferences(|p| p.notification_mode = mode);
    }

    pub fn set_restore_last_route(&mut self, enabled: bool) {
        self.update_preferences(|p| p.restore_last_route = enabled);
    }

    pub fn set_auto_open_inspector(&mut self, enabled: bool) {
        self.update_preferences(|p| p.auto_open_inspector = enabled);
    }

    pub fn set_show_code_files_default(&mut self, enabled: bool) {
        self.update_preferences(|p| p.show_code_files_default = enabled);
    }

    pub fn set_default_agent_preference(&mut self, value: Option<String>) {
        let normalized = value
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && s != super::AGENT_PRESET_DEFAULT);
        self.update_preferences(|p| p.default_agent = normalized);
    }

    pub fn set_default_thinking_preference(&mut self, value: Option<String>) {
        let normalized = value
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && s != super::THINKING_DEFAULT);
        self.update_preferences(|p| p.default_thinking = normalized);
    }

    pub fn set_timeline_utc_offset_preference(&mut self, offset_minutes: Option<i32>) {
        self.update_preferences(|p| {
            p.timeline_utc_offset_minutes = offset_minutes.map(|m| m.clamp(-12 * 60, 14 * 60));
        });
    }

    /// Toggles mobile FCM push opt-in (default OFF per DESIGN §底线 & 07-clients.md §FCM).
    /// Turning OFF clears any registered device token; turning ON probes hub `fcm_enabled` with
    /// `{ token: None }` when no token is registered yet.
    pub fn set_mobile_push_enabled(&mut self, enabled: bool) {
        self.update_preferences(|p| p.mobile_push_enabled = enabled);
        if self.is_unpaired() || !self.session.connection.state().is_connected() {
            return;
        }
        if !enabled || !self.fcm_token_registered {
            let _ = self.set_device_push_token(None);
        }
    }

    /// Sets the local `main`-tracking auto-update mode (`Auto` / `NotifyOnly` / `Off`).
    pub fn set_local_update_mode(&mut self, mode: crate::preferences::LocalUpdateMode) {
        self.update_preferences(|p| p.local_update_mode = mode);
    }

    // ---------------------------------------------------------------- Local `main` Auto-Updater

    /// Running desktop build commit SHA (or test-injected override).
    pub fn running_desktop_commit(&self) -> &str {
        self.local_updater
            .as_ref()
            .map(crate::local_updater::LocalUpdaterClient::running_commit)
            .unwrap_or(crate::local_updater::DESKTOP_BUILD_COMMIT)
    }

    /// Injects an isolated [`LocalUpdaterClient`] for unit and Headless UI tests.
    pub fn set_local_updater_for_tests(
        &mut self,
        client: crate::local_updater::LocalUpdaterClient,
    ) {
        self.local_updater = Some(client);
        self.local_update_available = true;
        let _ = self.poll_local_update(true);
    }

    /// Polls `$UT_HOME/run/local-update.json` (throttled unless `force` is true).
    pub fn poll_local_update(&mut self, force: bool) -> bool {
        let current_phase = self.local_update.as_ref().map(|s| s.phase);
        let Some(client) = &mut self.local_updater else {
            return false;
        };
        let Some(outcome) = client.poll(current_phase, force) else {
            return false;
        };
        if let Some(sha) = outcome.newly_auto_installed_sha {
            self.push_toast(
                format!(
                    "主端已自动更新至 {}",
                    crate::local_updater::short_sha(&sha)
                ),
                ToastTone::Positive,
            );
        }
        // Clear any prior "稍后" deferral if a newer target SHA landed on main.
        if let (Some(dismissed), Some(target)) = (
            self.dismissed_update_sha.as_deref(),
            outcome.snapshot.target_sha(),
        ) && !crate::local_updater::commits_match(dismissed, target)
        {
            self.dismissed_update_sha = None;
        }
        self.local_update = Some(outcome.snapshot);
        true
    }

    /// Whether the quiet T3 Code-style sidebar update banner should be displayed right now.
    pub fn should_show_local_update_banner(&self) -> bool {
        let running = self.running_desktop_commit();
        self.local_update.as_ref().is_some_and(|snap| {
            snap.should_show_sidebar_banner(running, self.dismissed_update_sha.as_deref())
        })
    }

    /// Defers the sidebar update banner for the current target commit ("稍后").
    pub fn dismiss_local_update_banner(&mut self) {
        if let Some(sha) = self
            .local_update
            .as_ref()
            .and_then(|s| s.target_sha().map(ToOwned::to_owned))
        {
            self.dismissed_update_sha = Some(sha);
        }
    }

    /// Triggers a detached `origin/main` update check (`local-main-updater.sh --check --detached`).
    pub fn check_local_updates(&mut self) -> bool {
        self.trigger_local_update_action(
            crate::local_updater::LocalUpdateAction::Check,
            crate::local_updater::LocalUpdatePhase::Checking,
            "正在检查 main 更新…",
            Some("正在检查 origin/main 更新…"),
        )
    }

    /// Triggers a detached background build & idle backend hot-swap (`--sync --detached`).
    pub fn sync_local_updates(&mut self) -> bool {
        self.dismissed_update_sha = None;
        self.trigger_local_update_action(
            crate::local_updater::LocalUpdateAction::Sync,
            crate::local_updater::LocalUpdatePhase::Building,
            "正在后台拉取并构建更新…",
            Some("已开始后台构建新版本，完成后会提示重启"),
        )
    }

    /// Applies staged updates and restarts `UnTread.app` (`--apply --detached`).
    pub fn apply_local_update(&mut self, force: bool, app_only: bool) -> bool {
        self.dismissed_update_sha = None;
        let running = self.running_desktop_commit().to_owned();
        let disk_only_restart = self.local_update.as_ref().is_some_and(|s| {
            s.pending_components.is_empty() && s.running_app_lags_installed(&running)
        });
        let action = if app_only || disk_only_restart {
            crate::local_updater::LocalUpdateAction::ApplyAppOnly
        } else if force {
            crate::local_updater::LocalUpdateAction::ApplyForce
        } else {
            crate::local_updater::LocalUpdateAction::Apply
        };
        self.trigger_local_update_action(
            action,
            crate::local_updater::LocalUpdatePhase::Applying,
            "正在应用更新并重启…",
            Some("正在应用更新并重启 UnTread…"),
        )
    }

    fn trigger_local_update_action(
        &mut self,
        action: crate::local_updater::LocalUpdateAction,
        optimistic_phase: crate::local_updater::LocalUpdatePhase,
        optimistic_msg: &str,
        toast: Option<&str>,
    ) -> bool {
        let Some(client) = &mut self.local_updater else {
            self.push_toast("当前设备未启用本机 main 自动更新", ToastTone::Pending);
            return false;
        };
        let snap_ref = self.local_update.as_ref();
        match client.trigger(action, snap_ref) {
            Ok(()) => {
                let snap = self.local_update.get_or_insert_with(Default::default);
                snap.phase = optimistic_phase;
                snap.message = Some(optimistic_msg.to_owned());
                snap.error = None;
                if let Some(t) = toast {
                    self.push_toast(t, ToastTone::Pending);
                }
                true
            }
            Err(err) => {
                if let Some(snap) = self.local_update.as_mut() {
                    snap.phase = crate::local_updater::LocalUpdatePhase::Failed;
                    snap.error = Some(err.clone());
                }
                self.push_toast(err, ToastTone::Danger);
                false
            }
        }
    }

    /// Restores every device preference to its factory default (T3 Code "Restore device defaults").
    pub fn restore_default_preferences(&mut self) {
        if self.preferences.is_default() {
            return;
        }
        self.preferences.reset_to_defaults();
        self.apply_preferences_to_runtime();
        self.persist_preferences();
        self.push_toast("已恢复本机默认设置", ToastTone::Positive);
    }

    pub(crate) fn apply_preferences_to_runtime(&mut self) {
        self.timeline_utc_offset_minutes = self.preferences.effective_utc_offset_minutes();
        self.artifact_browser.show_code_files = self.preferences.show_code_files_default;
        match self.preferences.theme_mode {
            ThemeMode::Dark => self.theme_dark = true,
            ThemeMode::Light => self.theme_dark = false,
            ThemeMode::System => {}
        }
    }

    pub(crate) fn persist_preferences(&mut self) {
        let Some(store) = &self.preferences_store else {
            return;
        };
        if let Err(err) = store.save(&self.preferences) {
            self.push_toast(format!("保存本机偏好失败：{err}"), ToastTone::Danger);
        }
    }

    /// Requests latest external source statuses (`Query::SourcesStatus`).
    pub fn refresh_sources_status(&mut self) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        self.sources_loading = true;
        self.sources_error = None;
        if let Err(err) = self.session.load_sources_status() {
            self.sources_loading = false;
            self.sources_error = Some(err.to_string());
        } else {
            self.poll_events();
        }
    }

    /// Triggers an on-demand external sources sync (`Command::SourcesSync`).
    pub fn sync_sources_now(&mut self, only: Option<String>) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        if self.sources_syncing {
            self.push_toast("数据源正在同步中，请稍候", ToastTone::Pending);
            return false;
        }
        match self.session.send_command(Command::SourcesSync { only }) {
            Ok(op_id) => {
                self.sources_syncing = true;
                self.sources_error = None;
                self.pending_actions
                    .insert(op_id, PendingWriteAction::SyncSources);
                self.push_toast("正在同步外部数据源…", ToastTone::Pending);
                self.poll_events();
                true
            }
            Err(err) => {
                self.sources_error = Some(err.to_string());
                self.push_toast(format!("触发数据源同步失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Requests non-secret hub diagnostics (`Query::HubDiagnostics`).
    pub fn refresh_hub_diagnostics(&mut self) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        self.diagnostics_loading = true;
        if self.session.load_hub_diagnostics().is_err() {
            self.diagnostics_loading = false;
        } else {
            self.poll_events();
        }
    }

    /// Requests live hot-reloadable hub operational settings (`Query::HubSettings`).
    pub fn refresh_hub_settings(&mut self) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        self.hub_settings_loading = true;
        self.hub_settings_error = None;
        if let Err(err) = self.session.load_hub_settings() {
            self.hub_settings_loading = false;
            self.hub_settings_error = Some(err.to_string());
        } else {
            self.poll_events();
        }
    }

    /// Requests the owner-managed Bot auto-send outbound allowlist (`Query::BotOutboundRules`).
    pub fn refresh_bot_outbound_rules(&mut self) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        self.bot_outbound_rules_loading = true;
        self.bot_outbound_rules_error = None;
        if let Err(err) = self.session.load_bot_outbound_rules() {
            self.bot_outbound_rules_loading = false;
            self.bot_outbound_rules_error = Some(err.to_string());
        } else {
            self.poll_events();
        }
    }

    /// Adds or re-enables one target in the owner-managed Bot auto-send allowlist.
    pub fn add_bot_outbound_rule(
        &mut self,
        channel: ut_protocol::api::views::ChannelKind,
        target: impl Into<String>,
    ) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        let target = target.into();
        let trimmed = target.trim().to_owned();
        if trimmed.is_empty() {
            self.bot_outbound_rules_error = Some("请输入目标群名、人名或仓库路径".to_owned());
            self.push_toast("请输入目标群名、人名或仓库路径", ToastTone::Danger);
            return false;
        }
        match self.session.send_command(Command::BotOutboundRuleAdd {
            channel,
            target: trimmed,
        }) {
            Ok(op_id) => {
                self.bot_outbound_rules_saving = true;
                self.bot_outbound_rules_error = None;
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::UpdateBotOutboundRules {
                        notice: "已加入 Bot 免批白名单",
                    },
                );
                self.poll_events();
                true
            }
            Err(err) => {
                self.bot_outbound_rules_error = Some(err.to_string());
                self.push_toast(format!("新增 Bot 免批规则失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Enables or pauses one Bot auto-send rule without deleting it.
    pub fn toggle_bot_outbound_rule(&mut self, rule_id: impl Into<String>, enabled: bool) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(Command::BotOutboundRuleToggle {
            rule_id: rule_id.into(),
            enabled,
        }) {
            Ok(op_id) => {
                self.bot_outbound_rules_saving = true;
                self.bot_outbound_rules_error = None;
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::UpdateBotOutboundRules {
                        notice: if enabled {
                            "已开启该目标的 Bot 免批直发"
                        } else {
                            "已暂停免批，后续发往该目标恢复审批"
                        },
                    },
                );
                self.poll_events();
                true
            }
            Err(err) => {
                self.bot_outbound_rules_error = Some(err.to_string());
                self.push_toast(format!("切换 Bot 免批规则失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Removes one Bot auto-send rule permanently.
    pub fn delete_bot_outbound_rule(&mut self, rule_id: impl Into<String>) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(Command::BotOutboundRuleDelete {
            rule_id: rule_id.into(),
        }) {
            Ok(op_id) => {
                self.bot_outbound_rules_saving = true;
                self.bot_outbound_rules_error = None;
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::UpdateBotOutboundRules {
                        notice: "已移除该 Bot 免批规则",
                    },
                );
                self.poll_events();
                true
            }
            Err(err) => {
                self.bot_outbound_rules_error = Some(err.to_string());
                self.push_toast(format!("移除 Bot 免批规则失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Persists safe operational hub settings (`Command::HubSettingsUpdate`) with zero-restart hot reload.
    pub fn update_hub_settings(&mut self, patch: HubSettingsPatch) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(Command::HubSettingsUpdate {
            patch: Box::new(patch),
        }) {
            Ok(op_id) => {
                self.hub_settings_saving = true;
                self.hub_settings_error = None;
                self.pending_actions
                    .insert(op_id, PendingWriteAction::UpdateHubSettings);
                self.poll_events();
                true
            }
            Err(err) => {
                self.hub_settings_error = Some(err.to_string());
                self.push_toast(format!("保存主端设置失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Enables or pauses one global scheduled job (`Command::JobToggle`).
    pub fn toggle_scheduled_job(&mut self, name: impl Into<String>, enabled: bool) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        let name = name.into();
        match self.session.send_command(Command::JobToggle {
            name: name.clone(),
            enabled,
        }) {
            Ok(op_id) => {
                self.hub_settings_saving = true;
                self.hub_settings_error = None;
                self.pending_actions
                    .insert(op_id, PendingWriteAction::ToggleJob { name, enabled });
                self.poll_events();
                true
            }
            Err(err) => {
                self.hub_settings_error = Some(err.to_string());
                self.push_toast(format!("切换定时任务失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Triggers one global scheduled job immediately (`Command::JobRunNow`).
    pub fn run_scheduled_job_now(&mut self, name: impl Into<String>) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        let name = name.into();
        if self.job_running.contains(&name) {
            self.push_toast("该定时任务正在触发中，请稍候", ToastTone::Pending);
            return false;
        }
        match self.session.send_command(Command::JobRunNow {
            name: name.clone(),
        }) {
            Ok(op_id) => {
                self.job_running.insert(name.clone());
                self.pending_actions
                    .insert(op_id, PendingWriteAction::RunJobNow { name });
                self.push_toast("正在触发定时任务…", ToastTone::Pending);
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(format!("立即运行定时任务失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Updates a role's default agent / model / node policy (`Command::RoleBindingUpdate`).
    pub fn update_role_binding(
        &mut self,
        role: RoleName,
        agent: impl Into<String>,
        model: Option<String>,
        node: Option<String>,
    ) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(Command::RoleBindingUpdate {
            role,
            agent: agent.into(),
            model,
            node,
        }) {
            Ok(op_id) => {
                self.role_saving = Some(role);
                self.hub_settings_error = None;
                self.pending_actions
                    .insert(op_id, PendingWriteAction::UpdateRoleBinding { role });
                self.poll_events();
                true
            }
            Err(err) => {
                self.hub_settings_error = Some(err.to_string());
                self.push_toast(format!("保存角色映射失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Updates a paired node's `max_parallel` and `seat_rank` (`Command::NodeSettings`).
    pub fn update_node_settings(
        &mut self,
        device: DeviceId,
        max_parallel: Option<u32>,
        seat_rank: Option<u32>,
    ) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(Command::NodeSettings {
            device: device.clone(),
            max_parallel,
            seat_rank,
        }) {
            Ok(op_id) => {
                self.node_settings_saving.insert(device.clone());
                self.pending_actions
                    .insert(op_id, PendingWriteAction::UpdateNodeSettings { device });
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(format!("保存节点设置失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Loads archived projects and archived threads for Settings -> 已归档.
    pub fn refresh_archived_items(&mut self) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        self.archived_loading = true;
        let _ = self.session.load_archived_projects();
        let _ = self.session.load_archived_threads(None);
        self.poll_events();
    }

    /// Archives or unarchives `project` (`Command::ProjectArchive`).
    pub fn archive_project(&mut self, project: ProjectId, archived: bool) -> bool {
        if !self.require_paired_for_write() {
            return false;
        }
        match self.session.send_command(Command::ProjectArchive {
            project: project.clone(),
            archived,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::ArchiveProject {
                        project_id: project,
                        archived,
                    },
                );
                self.poll_events();
                true
            }
            Err(err) => {
                self.push_toast(
                    format!(
                        "{}失败：{err}",
                        if archived { "归档项目" } else { "恢复项目" }
                    ),
                    ToastTone::Danger,
                );
                false
            }
        }
    }

    /// All currently known archived threads (newest activity first) for Settings -> 已归档.
    pub fn all_archived_threads(&self) -> Vec<&ut_protocol::api::views::ThreadView> {
        let mut threads: Vec<_> = self
            .session
            .store
            .threads
            .values()
            .filter(|t| t.status == ThreadStatus::Archived)
            .collect();
        threads.sort_by(|a, b| {
            let ta = a.last_item_at.unwrap_or(a.created_at);
            let tb = b.last_item_at.unwrap_or(b.created_at);
            tb.cmp(&ta).then_with(|| a.id.0.cmp(&b.id.0))
        });
        threads
    }

    /// Formats a plain-text, secret-free diagnostic summary suitable for clipboard copy.
    pub fn format_diagnostics_summary(&self) -> String {
        let commit = self.running_desktop_commit();
        let desktop_ver = if crate::local_updater::is_concrete_sha(commit) {
            format!(
                "UnTread Desktop v{} ({})",
                env!("CARGO_PKG_VERSION"),
                crate::local_updater::short_sha(commit)
            )
        } else {
            format!("UnTread Desktop v{}", env!("CARGO_PKG_VERSION"))
        };
        let mut lines = vec![
            desktop_ver,
            format!("连接状态: {}", self.connection_status_label()),
            format!(
                "外观与输入: 主题={} / 密度={} / 发送键={}",
                self.preferences.theme_mode.label(),
                self.preferences.font_scale.label(),
                self.preferences.send_shortcut.label(),
            ),
        ];
        if let Some(u) = &self.local_update {
            lines.push(format!(
                "本地 main 更新: {} (模式={})",
                u.sidebar_headline(commit),
                self.preferences.local_update_mode.label()
            ));
        }
        if let Some(d) = &self.hub_diagnostics {
            lines.push(format!(
                "Hub: v{} (protocol v{}, schema v{}, uptime {}s, tz={})",
                d.hub_version, d.protocol_version, d.schema_version, d.uptime_secs, d.active_tz
            ));
            if let Some(home) = &d.home_display {
                lines.push(format!("数据目录: {home}"));
            }
            lines.push(format!(
                "存储: ut.db {} KB · ut-kb {} KB ({})",
                d.db_size_bytes / 1024,
                d.kb_size_bytes / 1024,
                d.kb_engine
            ));
            lines.push(format!(
                "连接与源: 飞书={} · 中继={} · 外部源={} 已启用 ({} 异常)",
                d.feishu_state, d.relay_state, d.sources_enabled, d.sources_failing
            ));
        }
        lines.join("\n")
    }

    // ---------------------------------------------------------------- S3 Knowledge Base Explorer

    /// Opens the dedicated S3 Knowledge Base Explorer route (`DesktopRoute::Knowledge`).
    pub fn open_knowledge(&mut self) {
        self.close_inspector();
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Knowledge;
        self.user_navigated_since_startup = true;
        if self.session.connection.state().is_connected() {
            let _ = self.session.query(ut_protocol::api::Query::KbOverview);
            if self.kb_explorer_query.chars().count() >= KB_SEARCH_MIN_CHARS {
                self.dispatch_knowledge_search();
            }
            self.poll_events();
        }
    }

    /// Updates the Knowledge Explorer search query and dispatches `Query::KbSearch` when ≥ 2 chars.
    pub fn set_knowledge_query(&mut self, query: impl Into<String>) {
        let q = query.into();
        let trimmed = q.trim().to_owned();
        self.kb_explorer_query = trimmed.clone();
        self.kb_explorer_reply = None;
        self.kb_explorer_error = None;
        if trimmed.chars().count() < KB_SEARCH_MIN_CHARS {
            self.kb_explorer_loading = false;
            return;
        }
        self.dispatch_knowledge_search();
    }

    /// Updates the Knowledge Explorer domain filter (`None` = all domains) and re-runs active search.
    pub fn set_kb_domain_filter(&mut self, domain: Option<String>) {
        if self.kb_domain_filter == domain {
            return;
        }
        self.kb_domain_filter = domain;
        self.kb_explorer_reply = None;
        self.kb_explorer_error = None;
        if self.kb_explorer_query.chars().count() >= KB_SEARCH_MIN_CHARS {
            self.dispatch_knowledge_search();
        }
    }

    fn dispatch_knowledge_search(&mut self) {
        if !self.session.connection.state().is_connected() {
            self.kb_explorer_loading = false;
            self.kb_explorer_reply = None;
            return;
        }
        self.kb_explorer_loading = true;
        let query = self.kb_explorer_query.clone();
        let domain = self.kb_domain_filter.clone();
        if let Err(err) = self.session.query(ut_protocol::api::Query::KbSearch {
            query,
            domain,
            limit: Some(KB_EXPLORER_SEARCH_LIMIT),
        }) {
            self.kb_explorer_loading = false;
            self.kb_explorer_error = Some(err.to_string());
        } else {
            self.poll_events();
        }
    }

    // ---------------------------------------------------------------- Internal reply/outcome hooks

    pub(crate) fn apply_sources_status_reply(&mut self, reply: SourcesStatusReply) {
        self.sources_status = Some(reply);
        self.sources_loading = false;
        self.sources_error = None;
    }

    pub(crate) fn apply_hub_diagnostics_reply(&mut self, diag: HubDiagnosticsView) {
        self.hub_diagnostics = Some(diag);
        self.diagnostics_loading = false;
    }

    pub(crate) fn apply_hub_settings_reply(&mut self, view: HubSettingsView) {
        self.hub_settings = Some(view);
        self.hub_settings_loading = false;
        self.hub_settings_error = None;
    }

    pub(crate) fn apply_bot_outbound_rules_reply(
        &mut self,
        reply: ut_protocol::api::views::BotOutboundRulesReply,
    ) {
        self.bot_outbound_rules = reply.rules;
        self.bot_outbound_rules_loading = false;
        self.bot_outbound_rules_error = None;
    }

    pub(crate) fn apply_archived_projects_reply(
        &mut self,
        projects: Vec<ut_protocol::api::views::ProjectView>,
    ) {
        self.archived_projects = projects;
        self.archived_loading = false;
    }

    /// Peak-End seamless restart: if `restore_last_route` is enabled and the user hasn't navigated
    /// manually since launch, restore the cached active project/thread once live `Bootstrap` lands.
    pub(crate) fn maybe_restore_last_route_after_bootstrap(&mut self) {
        let Some((cached_project, cached_thread)) = self.session.take_restored_active_location()
        else {
            return;
        };
        if !self.preferences.restore_last_route
            || self.user_navigated_since_startup
            || self.is_unpaired()
        {
            return;
        }
        if let Some(lane) = cached_thread
            && let Some(thread) = self.session.store.threads.get(&lane).cloned()
            && thread.status != ThreadStatus::Archived
        {
            if let Some(pid) = thread.project_id.clone() {
                if self.session.store.projects.contains_key(&pid) {
                    self.select_thread(lane);
                    return;
                }
            } else if lane.0 == "console:main" {
                self.open_main_chat();
                return;
            }
        }
        if let Some(pid) = cached_project
            && self.session.store.projects.contains_key(&pid)
        {
            self.open_project(pid, super::ProjectMode::Dossier);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::outbox_mentions_attachment;
    use crate::profile_store::PairedProfileStore;
    use crate::store::HubCacheStore;

    #[test]
    fn settings_search_finds_chinese_and_english_terms() {
        assert_eq!(SettingsSection::search("").len(), SettingsSection::ALL.len());
        let theme_hits = SettingsSection::search("深色");
        assert!(theme_hits.contains(&SettingsSection::Appearance));
        let source_hits = SettingsSection::search("8580");
        assert!(source_hits.contains(&SettingsSection::Sources));
        let key_hits = SettingsSection::search("shortcut");
        assert!(key_hits.contains(&SettingsSection::Keybindings));
        for q in ["飞书", "静音", "分拣", "triage", "Mute"] {
            assert!(SettingsSection::search(q).contains(&SettingsSection::Feishu), "{q}");
        }
        for q in ["早报", "定时", "cron", "Jobs"] {
            assert!(SettingsSection::search(q).contains(&SettingsSection::Jobs), "{q}");
        }
        assert!(!SettingsSection::search("深色").contains(&SettingsSection::Feishu));
    }

    #[test]
    fn settings_sections_group_and_ids_are_unique() {
        assert_eq!(SettingsSection::Feishu.group(), SettingsGroup::Connections);
        assert_eq!(SettingsSection::Jobs.group(), SettingsGroup::Agents);
        assert_eq!(SettingsSection::Feishu.test_id(), "settings-nav-feishu");
        assert_eq!(SettingsSection::Jobs.test_id(), "settings-nav-jobs");
        let ids: std::collections::BTreeSet<_> =
            SettingsSection::ALL.iter().map(|s| s.test_id()).collect();
        assert_eq!(ids.len(), SettingsSection::ALL.len());
    }

    #[test]
    fn settings_feishu_and_jobs_sections_hydrate_hub_settings() {
        let mut app = DesktopAppState::new_connected_demo();
        app.hub_settings = None;
        app.open_settings(SettingsSection::Feishu);
        assert!(
            app.hub_settings
                .as_ref()
                .is_some_and(|h| !h.feishu.known_chats.is_empty())
        );
        app.hub_settings = None;
        app.set_settings_section(SettingsSection::Jobs);
        assert!(app.hub_settings.as_ref().is_some_and(|h| !h.jobs.is_empty()));
        assert!(!app.hub_settings_loading);
    }

    #[test]
    fn settings_navigation_sources_diagnostics_archive_and_knowledge_flow() {
        let dir = tempfile::TempDir::new().unwrap();
        let pstore = PairedProfileStore::new(dir.path());
        let keys = crate::keystore::DeviceKeyStore::new_mock(
            crate::platform::KeystoreBackend::MacOsKeychain,
        )
        .unwrap();
        let mut app = DesktopAppState::startup_with(Some(pstore.clone()), Ok(keys));
        app.open_today();

        // Open Settings -> remembers previous route, Esc/close returns cleanly.
        app.open_settings(SettingsSection::Appearance);
        assert_eq!(
            app.route,
            DesktopRoute::Settings(SettingsSection::Appearance)
        );
        app.set_theme_mode(ThemeMode::Dark);
        app.set_font_scale(FontScale::Comfortable);
        app.set_send_shortcut(SendShortcut::CmdEnter);
        app.set_show_code_files_default(true);
        assert!(app.artifact_browser.show_code_files);
        assert_eq!(app.preferences.changed_count(), 4);

        // Reloading from disk keeps the persisted device preferences.
        let reloaded = pstore.preferences_store().load();
        assert_eq!(reloaded.theme_mode, ThemeMode::Dark);
        assert_eq!(reloaded.send_shortcut, SendShortcut::CmdEnter);

        // Restore defaults clears every override.
        app.restore_default_preferences();
        assert!(app.preferences.is_default());
        assert!(!app.artifact_browser.show_code_files);

        // External sources status & on-demand sync.
        app.set_settings_section(SettingsSection::Sources);
        assert!(app.sources_status.as_ref().is_some_and(|s| s.configured));
        assert!(app.sync_sources_now(None));
        assert!(!app.sources_syncing);
        assert!(app.sources_status.as_ref().is_some_and(|s| !s.sources.is_empty()));

        // Diagnostics & summary formatting.
        app.set_settings_section(SettingsSection::Diagnostics);
        assert!(app.hub_diagnostics.is_some());
        let summary = app.format_diagnostics_summary();
        assert!(summary.contains("UnTread Desktop"));
        assert!(summary.contains("Hub:"));

        // Project archive & unarchive roundtrip.
        let first_pid = app
            .session
            .store
            .projects_sorted()
            .first()
            .expect("demo has projects")
            .id
            .clone();
        assert!(app.archive_project(first_pid.clone(), true));
        assert!(!app.session.store.projects.contains_key(&first_pid));
        app.set_settings_section(SettingsSection::Archived);
        assert!(app.archived_projects.iter().any(|p| p.id == first_pid));
        assert!(app.archive_project(first_pid.clone(), false));
        assert!(app.session.store.projects.contains_key(&first_pid));

        // Toggle closes back to Today.
        app.toggle_settings();
        assert_eq!(app.route, DesktopRoute::Today);

        // S3 Knowledge Explorer route + search + domain filter.
        app.open_knowledge();
        assert_eq!(app.route, DesktopRoute::Knowledge);
        app.set_kb_domain_filter(Some("work".into()));
        app.set_knowledge_query("排班");
        assert!(!app.kb_explorer_loading);
    }

    #[test]
    fn peak_end_route_restore_reopens_cached_project_thread_when_enabled() {
        let dir = tempfile::TempDir::new().unwrap();
        let cache = HubCacheStore::new(dir.path());
        let mut first = DesktopAppState::new_connected_demo_with_cache(cache.clone());
        let pid = first
            .session
            .store
            .projects_sorted()
            .first()
            .unwrap()
            .id
            .clone();
        let lane = first
            .session
            .store
            .threads_for_project(&pid)
            .first()
            .unwrap()
            .id
            .clone();
        first.select_thread(lane.clone());
        drop(first);

        let mut second = DesktopAppState::new_connected_demo_with_cache(cache);
        second.route = DesktopRoute::Today;
        second.user_navigated_since_startup = false;
        second.maybe_restore_last_route_after_bootstrap();
        assert_eq!(
            second.route,
            DesktopRoute::Project {
                project_id: pid,
                mode: super::super::ProjectMode::Thread,
            }
        );
        assert_eq!(second.active_lane, lane);
    }

    #[test]
    fn outbox_attachment_reminder_detects_mentions_and_ignores_negations() {
        assert!(outbox_mentions_attachment("详细方案见附件，请查收。"));
        assert!(outbox_mentions_attachment("Please see the attached report."));
        assert!(outbox_mentions_attachment("附上最新排班表供确认"));
        assert!(!outbox_mentions_attachment("本次同步无附件，正文已写全。"));
        assert!(!outbox_mentions_attachment("没有附件，明天会上口头说明。"));
        assert!(!outbox_mentions_attachment("Summary only, no attachment needed."));
        assert!(!outbox_mentions_attachment("明天上午 10 点同步最新进度。"));
    }

    #[test]
    fn one_click_send_busy_clears_after_failed_or_blocked_preflight() {
        use ut_protocol::api::types::{ApprovalId, OutboxId};

        let mut app = DesktopAppState::new_connected_demo();
        let ob_id = OutboxId::from("ob_harbor_team_1");
        let appr_id = ApprovalId::from("ap_send_team");

        app.session.transport.expect_fake().set_deferred(true);
        assert!(app.one_click_send_outbox(ob_id.clone()));
        assert!(
            app.is_one_click_send_busy(&ob_id, &appr_id),
            "in-flight one-click preflight should mark send busy"
        );
        // Simulate draft edit happening in editor while preflight is in flight so auto-approve blocks.
        app.set_outbox_draft(ob_id.clone(), "预检在途时改动了正文".to_owned());
        app.session.transport.expect_fake().deliver_all();
        app.poll_events();

        assert!(
            !app.is_one_click_send_busy(&ob_id, &appr_id),
            "blocked preflight must clear busy state immediately instead of sticking"
        );
        assert!(
            app.session.restored_pending_actions().is_empty(),
            "persisted pending intents must also drop the completed preflight"
        );
    }

    #[test]
    fn knowledge_query_and_domain_changes_while_offline_clear_stale_hits() {
        let mut app = DesktopAppState::new_connected_demo();
        app.open_knowledge();
        app.set_knowledge_query("排班规则");
        assert!(
            app.kb_explorer_reply.is_some(),
            "online search should populate hits"
        );

        // `⌘K` palette search uses its own slot and must NOT clobber Knowledge Explorer results.
        app.open_command_palette();
        app.set_command_palette_query("值班交接");
        app.close_command_palette();
        assert_eq!(app.kb_explorer_query, "排班规则");
        assert!(
            app.kb_explorer_reply.is_some(),
            "closing ⌘K palette must keep Knowledge Explorer results intact"
        );

        app.session.on_disconnected("offline");
        app.set_knowledge_query("发布说明");
        assert!(
            app.kb_explorer_reply.is_none(),
            "changing query while offline must clear stale hits"
        );

        app.set_kb_domain_filter(Some("work".to_owned()));
        assert!(
            app.kb_explorer_reply.is_none(),
            "changing domain filter while offline must keep stale hits cleared"
        );
    }
}
