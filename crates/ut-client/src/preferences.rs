//! Device-local user preferences (`preferences.json`, 0600, zero secrets), modelled on T3 Code's
//! persistent client preferences so theme, density, composer send shortcut, notifications, default
//! agent/thinking, inspector defaults, and seamless route restore survive restarts cleanly.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::app_state::DEFAULT_TIMELINE_UTC_OFFSET_MINUTES;

const FILE: &str = "preferences.json";

/// Appearance mode preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub const fn id(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }
}

/// UI typography & spacing density preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontScale {
    Compact,
    #[default]
    Default,
    Comfortable,
}

impl FontScale {
    pub const ALL: [Self; 3] = [Self::Compact, Self::Default, Self::Comfortable];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Default => "default",
            Self::Comfortable => "comfortable",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Compact => "紧凑",
            Self::Default => "标准",
            Self::Comfortable => "宽松",
        }
    }

    pub const fn factor(self) -> f32 {
        match self {
            Self::Compact => 0.92,
            Self::Default => 1.0,
            Self::Comfortable => 1.08,
        }
    }
}

/// Chat composer submit keybinding preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendShortcut {
    /// Enter sends; Shift+Enter inserts a newline.
    #[default]
    Enter,
    /// Cmd+Enter (macOS) / Ctrl+Enter sends; Enter inserts a newline.
    CmdEnter,
}

impl SendShortcut {
    pub const ALL: [Self; 2] = [Self::Enter, Self::CmdEnter];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Enter => "enter",
            Self::CmdEnter => "cmd_enter",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Enter => "Enter 发送",
            Self::CmdEnter => "⌘Enter 发送",
        }
    }

    pub const fn hint(self) -> &'static str {
        match self {
            Self::Enter => "Enter 发送 · Shift+Enter 换行",
            Self::CmdEnter => "⌘Enter 发送 · Enter 换行",
        }
    }
}

/// System notification mode when a thread finishes, fails, or needs approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationMode {
    Off,
    #[default]
    Banner,
    Sound,
    BannerAndSound,
}

impl NotificationMode {
    pub const ALL: [Self; 4] = [Self::Off, Self::Banner, Self::Sound, Self::BannerAndSound];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Banner => "banner",
            Self::Sound => "sound",
            Self::BannerAndSound => "banner_and_sound",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "关闭",
            Self::Banner => "仅系统通知",
            Self::Sound => "仅提示音",
            Self::BannerAndSound => "通知 + 提示音",
        }
    }
}

/// Local `main`-tracking auto-update mode (T3 Code-style background pre-build + restart prompt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalUpdateMode {
    /// Periodically fetch `origin/main`, pre-build changed binaries in background, hot-swap idle
    /// backend services, and prompt in the sidebar to restart `UnTread.app`.
    #[default]
    Auto,
    /// Only check `origin/main` and show the sidebar update banner; build/install when clicked.
    NotifyOnly,
    /// Disable background checks (manual "检查更新" in Settings remains available).
    Off,
}

impl LocalUpdateMode {
    pub const ALL: [Self; 3] = [Self::Auto, Self::NotifyOnly, Self::Off];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::NotifyOnly => "notify_only",
            Self::Off => "off",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动准备更新",
            Self::NotifyOnly => "仅提示",
            Self::Off => "关闭",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Auto => {
                "后台每 5 分钟同步 main 增量构建；后端空闲自动热更，桌面端就绪后在侧栏提示重启"
            }
            Self::NotifyOnly => "定时检查 main 新提交并在侧栏提示，等你点击后再开始编译和更新",
            Self::Off => "暂停后台检查，仍可在设置里随时手动点「检查更新」",
        }
    }
}

fn default_true() -> bool {
    true
}

/// Device-local non-secret user preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserPreferences {
    pub theme_mode: ThemeMode,
    pub font_scale: FontScale,
    pub send_shortcut: SendShortcut,
    pub notification_mode: NotificationMode,
    /// Peak-End seamless restart: reopen the last active project/thread after live bootstrap.
    #[serde(default = "default_true")]
    pub restore_last_route: bool,
    /// Automatically open the right-hand `活页` inspector when clicking evidence or outbox items.
    #[serde(default = "default_true")]
    pub auto_open_inspector: bool,
    /// Show source code files by default in the inspector's `产物与文件` browser.
    #[serde(default)]
    pub show_code_files_default: bool,
    /// Preferred agent preset value for newly opened threads (`None` = follow role default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<String>,
    /// Preferred thinking/effort level for newly opened threads (`None` = model default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_thinking: Option<String>,
    /// Optional device timezone offset in minutes from UTC (`None` = UTC+8 / 480).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline_utc_offset_minutes: Option<i32>,
    /// Mobile FCM push notification opt-in (strictly default OFF per DESIGN §底线 & 12 §5.2).
    #[serde(default)]
    pub mobile_push_enabled: bool,
    /// Local `main`-tracking auto-update policy for self-built desktop/hub installations.
    #[serde(default)]
    pub local_update_mode: LocalUpdateMode,
}

impl Default for UserPreferences {
    fn default() -> Self {
        Self {
            theme_mode: ThemeMode::System,
            font_scale: FontScale::Default,
            send_shortcut: SendShortcut::Enter,
            notification_mode: NotificationMode::Banner,
            restore_last_route: true,
            auto_open_inspector: true,
            show_code_files_default: false,
            default_agent: None,
            default_thinking: None,
            timeline_utc_offset_minutes: None,
            mobile_push_enabled: false,
            local_update_mode: LocalUpdateMode::Auto,
        }
    }
}

impl UserPreferences {
    /// Returns `true` when every setting equals its factory default.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Number of settings modified away from their factory defaults (for the Settings reset button).
    pub fn changed_count(&self) -> usize {
        let d = Self::default();
        usize::from(self.theme_mode != d.theme_mode)
            + usize::from(self.font_scale != d.font_scale)
            + usize::from(self.send_shortcut != d.send_shortcut)
            + usize::from(self.notification_mode != d.notification_mode)
            + usize::from(self.restore_last_route != d.restore_last_route)
            + usize::from(self.auto_open_inspector != d.auto_open_inspector)
            + usize::from(self.show_code_files_default != d.show_code_files_default)
            + usize::from(self.default_agent != d.default_agent)
            + usize::from(self.default_thinking != d.default_thinking)
            + usize::from(self.timeline_utc_offset_minutes != d.timeline_utc_offset_minutes)
            + usize::from(self.mobile_push_enabled != d.mobile_push_enabled)
            + usize::from(self.local_update_mode != d.local_update_mode)
    }

    /// Effective calendar day-bucketing offset in minutes (clamped to valid UTC offsets).
    pub fn effective_utc_offset_minutes(&self) -> i32 {
        self.timeline_utc_offset_minutes
            .map(|m| m.clamp(-12 * 60, 14 * 60))
            .unwrap_or(DEFAULT_TIMELINE_UTC_OFFSET_MINUTES)
    }

    /// Resets every field to its factory default.
    pub fn reset_to_defaults(&mut self) {
        *self = Self::default();
    }
}

/// Atomic owner-only store for [`UserPreferences`] next to `paired-hub.json`.
#[derive(Debug, Clone)]
pub struct PreferencesStore {
    dir: PathBuf,
}

impl PreferencesStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Loads saved preferences, returning [`UserPreferences::default`] if absent or unparseable.
    pub fn load(&self) -> UserPreferences {
        let Ok(raw) = std::fs::read(self.path()) else {
            return UserPreferences::default();
        };
        serde_json::from_slice(&raw).unwrap_or_default()
    }

    /// Atomically persists `prefs` (0700 dir, 0600 temp file + rename).
    pub fn save(&self, prefs: &UserPreferences) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let body = serde_json::to_vec_pretty(prefs).map_err(std::io::Error::other)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
        tmp.write_all(&body)?;
        tmp.as_file().sync_all()?;
        tmp.persist(self.path()).map_err(|e| e.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_empty_json_deserialize_cleanly() {
        let empty: UserPreferences = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, UserPreferences::default());
        assert!(empty.is_default());
        assert_eq!(empty.changed_count(), 0);
        assert_eq!(
            empty.effective_utc_offset_minutes(),
            DEFAULT_TIMELINE_UTC_OFFSET_MINUTES
        );
    }

    #[test]
    fn save_and_reload_roundtrips_with_owner_permissions() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = PreferencesStore::new(dir.path());
        assert_eq!(store.load(), UserPreferences::default());

        let prefs = UserPreferences {
            theme_mode: ThemeMode::Dark,
            font_scale: FontScale::Comfortable,
            send_shortcut: SendShortcut::CmdEnter,
            notification_mode: NotificationMode::BannerAndSound,
            restore_last_route: false,
            show_code_files_default: true,
            default_agent: Some("claude:claude-opus-5-5".into()),
            default_thinking: Some("high".into()),
            timeline_utc_offset_minutes: Some(9 * 60),
            ..UserPreferences::default()
        };
        assert_eq!(prefs.changed_count(), 9);

        store.save(&prefs).unwrap();
        let reloaded = store.load();
        assert_eq!(reloaded, prefs);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let mut reset = reloaded;
        reset.reset_to_defaults();
        assert!(reset.is_default());
        assert_eq!(reset.changed_count(), 0);
    }
}
