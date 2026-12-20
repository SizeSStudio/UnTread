//! T3 Code-style local `main`-tracking auto-updater client bridge.
//!
//! Reads the atomic status file written by `scripts/local-main-updater.sh`
//! (`$UT_HOME/run/local-update.json`), reconciles it with this running binary's compile-time
//! commit (`UT_GIT_SHA`), and triggers detached update actions (`--check`, `--sync`, `--apply`)
//! without blocking the UI thread or executing arbitrary commands.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

/// Compile-time git commit SHA baked into `ut-client` / `ut-app` (`build.rs`).
pub const DESKTOP_BUILD_COMMIT: &str = match option_env!("UT_GIT_SHA") {
    Some(s) if !s.is_empty() => s,
    _ => "unknown",
};

/// Poll interval while an active check/build/apply/wait is in flight.
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Poll interval when steady (`up_to_date`, `available`, `ready`, `failed`).
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(12);

/// Returns up to 8 characters of a commit SHA without panicking on short or non-ASCII strings.
pub fn short_sha(sha: &str) -> &str {
    let trimmed = sha.trim();
    match trimmed.char_indices().nth(8) {
        Some((idx, _)) => &trimmed[..idx],
        None => trimmed,
    }
}

/// Returns `true` when `sha` looks like a concrete hexadecimal git commit hash.
pub fn is_concrete_sha(sha: &str) -> bool {
    let s = sha.trim();
    s.len() >= 7 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Prefix-safe commit equality (`abcdef12` matches `abcdef123456...`).
pub fn commits_match(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if !is_concrete_sha(a) || !is_concrete_sha(b) {
        return false;
    }
    let a_low = a.to_ascii_lowercase();
    let b_low = b.to_ascii_lowercase();
    a_low.starts_with(&b_low) || b_low.starts_with(&a_low)
}

/// Human-readable label for a local UnTread binary component.
pub fn component_label(component: &str) -> &'static str {
    match component {
        "ut-app" => "桌面端",
        "ut-hub" => "主端",
        "ut-node" => "节点",
        "ut" => "CLI",
        _ => "组件",
    }
}

/// Lifecycle phase written by `scripts/local-main-updater.sh` into `local-update.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalUpdatePhase {
    #[default]
    UpToDate,
    Checking,
    Available,
    Building,
    Ready,
    WaitingIdle,
    Applying,
    Failed,
}

impl LocalUpdatePhase {
    pub const fn is_busy(self) -> bool {
        matches!(self, Self::Checking | Self::Building | Self::Applying)
    }

    pub const fn is_actionable(self) -> bool {
        matches!(
            self,
            Self::Available
                | Self::Building
                | Self::Ready
                | Self::WaitingIdle
                | Self::Applying
                | Self::Failed
        )
    }
}

/// One commit summary between the installed commit and `origin/main`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalUpdateCommit {
    pub sha: String,
    pub short_sha: String,
    pub subject: String,
}

/// Snapshot persisted atomically at `$UT_HOME/run/local-update.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalUpdateSnapshot {
    pub schema_version: u32,
    pub branch: String,
    pub phase: LocalUpdatePhase,
    pub repo_dir: Option<String>,
    pub updater_script: Option<String>,
    pub current_sha: Option<String>,
    pub remote_sha: Option<String>,
    pub staged_sha: Option<String>,
    pub behind_count: u32,
    pub commits: Vec<LocalUpdateCommit>,
    pub affected_components: Vec<String>,
    pub pending_components: Vec<String>,
    pub installed_components: BTreeMap<String, String>,
    pub active_runs: u32,
    /// Whether `active_runs` came from a successful, validated SQLite query.
    /// Missing/false is fail-closed: backend updates must not be treated as idle.
    pub active_runs_known: bool,
    pub checked_at_ms: i64,
    pub updated_at_ms: i64,
    pub message: Option<String>,
    pub error: Option<String>,
    pub auto_installed_sha: Option<String>,
}

impl LocalUpdateSnapshot {
    /// True when the on-disk `UnTread.app` binary has already been updated past this running
    /// process's compile-time commit, so a simple restart picks up the newer desktop build.
    pub fn running_app_lags_installed(&self, running_commit: &str) -> bool {
        if !is_concrete_sha(running_commit) {
            return false;
        }
        self.installed_components
            .get("ut-app")
            .is_some_and(|disk| is_concrete_sha(disk) && !commits_match(running_commit, disk))
    }

    /// Effective phase accounting for an already-installed-on-disk `UnTread.app` newer than this
    /// running process.
    pub fn effective_phase(&self, running_commit: &str) -> LocalUpdatePhase {
        if self.phase == LocalUpdatePhase::UpToDate
            && self.running_app_lags_installed(running_commit)
        {
            LocalUpdatePhase::Ready
        } else {
            self.phase
        }
    }

    /// Target commit SHA that an update banner or notification refers to.
    pub fn target_sha(&self) -> Option<&str> {
        self.remote_sha
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.installed_components
                    .get("ut-app")
                    .map(String::as_str)
                    .filter(|s| !s.trim().is_empty())
            })
    }

    /// Whether the quiet T3 Code-style sidebar update button/banner should be visible.
    pub fn should_show_sidebar_banner(
        &self,
        running_commit: &str,
        dismissed_sha: Option<&str>,
    ) -> bool {
        let phase = self.effective_phase(running_commit);
        if !phase.is_actionable() {
            return false;
        }
        // Always show active progress (`Building` / `Applying`) even if user deferred earlier.
        if phase.is_busy() {
            return true;
        }
        if let (Some(dismissed), Some(target)) = (dismissed_sha, self.target_sha())
            && commits_match(dismissed, target)
        {
            return false;
        }
        true
    }

    /// Concise 1-line title for the sidebar update button.
    pub fn sidebar_headline(&self, running_commit: &str) -> String {
        let phase = self.effective_phase(running_commit);
        let target = self.target_sha().map(short_sha).unwrap_or("main");
        match phase {
            LocalUpdatePhase::UpToDate => format!("已是最新 ({target})"),
            LocalUpdatePhase::Checking => "正在检查 main 更新…".to_owned(),
            LocalUpdatePhase::Available => {
                if self.behind_count > 0 {
                    format!("main 有 {} 个新更新", self.behind_count)
                } else {
                    format!("发现新版本 ({target})")
                }
            }
            LocalUpdatePhase::Building => format!("正在后台构建 ({target})…"),
            LocalUpdatePhase::Ready => format!("新版本 {target} 已就绪"),
            LocalUpdatePhase::WaitingIdle => {
                if !self.active_runs_known {
                    "更新就绪 · 无法确认任务是否空闲".to_owned()
                } else if self.active_runs > 0 {
                    format!("更新就绪 · 等 {} 个任务结束", self.active_runs)
                } else {
                    format!("后端更新 {target} 已就绪")
                }
            }
            LocalUpdatePhase::Applying => "正在应用更新并重启…".to_owned(),
            LocalUpdatePhase::Failed => "自动更新失败".to_owned(),
        }
    }

    /// Secondary subtitle in the sidebar update button (component summary or status).
    pub fn sidebar_subline(&self, running_commit: &str) -> String {
        let phase = self.effective_phase(running_commit);
        if phase == LocalUpdatePhase::Failed {
            return self
                .error
                .as_deref()
                .or(self.message.as_deref())
                .unwrap_or("点此查看原因或重试")
                .to_owned();
        }
        if self.phase == LocalUpdatePhase::UpToDate
            && self.running_app_lags_installed(running_commit)
        {
            return "磁盘已是新版，重启桌面端生效".to_owned();
        }
        let comps = self.pending_component_labels(running_commit);
        if !comps.is_empty() {
            let joined = comps.join(" · ");
            return match phase {
                LocalUpdatePhase::Ready => format!("{joined} · 点击重启更新"),
                LocalUpdatePhase::Available => format!("涉及 {joined}"),
                LocalUpdatePhase::Building => format!("增量编译 {joined}"),
                LocalUpdatePhase::WaitingIdle => {
                    if self.active_runs_known {
                        format!("待热更 {joined}")
                    } else {
                        format!("待热更 {joined} · 无法确认任务是否空闲")
                    }
                }
                LocalUpdatePhase::Applying => format!("正在替换 {joined}"),
                _ => joined,
            };
        }
        self.message
            .clone()
            .unwrap_or_else(|| format!("跟踪 origin/{}", self.branch_or_main()))
    }

    /// Primary button text on the right side of the sidebar banner.
    pub fn primary_action_label(&self, running_commit: &str) -> Option<&'static str> {
        match self.effective_phase(running_commit) {
            LocalUpdatePhase::Available => Some("更新"),
            LocalUpdatePhase::Ready => Some("重启更新"),
            LocalUpdatePhase::WaitingIdle => Some("详情"),
            LocalUpdatePhase::Failed => Some("重试"),
            LocalUpdatePhase::UpToDate
            | LocalUpdatePhase::Checking
            | LocalUpdatePhase::Building
            | LocalUpdatePhase::Applying => None,
        }
    }

    /// Returns human labels of components still pending update.
    pub fn pending_component_labels(&self, running_commit: &str) -> Vec<&'static str> {
        let mut labels: Vec<&'static str> = self
            .pending_components
            .iter()
            .map(|c| component_label(c))
            .collect();
        if labels.is_empty() && self.running_app_lags_installed(running_commit) {
            labels.push("桌面端");
        }
        labels
    }

    /// True when `ut-node` is NOT part of the pending update (safe reassurance that live ACP
    /// sessions will stay untouched).
    /// True only when the updater has positively verified that no active run exists.
    pub fn backend_is_known_idle(&self) -> bool {
        self.active_runs_known && self.active_runs == 0
    }

    pub fn node_stays_untouched(&self) -> bool {
        !self.pending_components.iter().any(|c| c == "ut-node")
            && !self.affected_components.iter().any(|c| c == "ut-node")
    }

    /// True when only `UnTread.app` needs a restart (disk already up-to-date or only `ut-app` pending).
    pub fn is_app_restart_only(&self, running_commit: &str) -> bool {
        if self.phase == LocalUpdatePhase::UpToDate
            && self.running_app_lags_installed(running_commit)
        {
            return true;
        }
        self.pending_components.len() == 1 && self.pending_components[0] == "ut-app"
    }

    pub fn branch_or_main(&self) -> &str {
        if self.branch.trim().is_empty() {
            "main"
        } else {
            self.branch.trim()
        }
    }
}

/// Fixed allowlisted updater subcommands (never arbitrary shell input).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalUpdateAction {
    Check,
    Sync,
    Apply,
    ApplyForce,
    ApplyAppOnly,
}

impl LocalUpdateAction {
    fn cli_args(self) -> &'static [&'static str] {
        match self {
            Self::Check => &["--check", "--detached"],
            Self::Sync => &["--sync", "--detached"],
            Self::Apply => &["--apply", "--detached"],
            Self::ApplyForce => &["--apply", "--force", "--detached"],
            Self::ApplyAppOnly => &["--apply", "--app-only", "--detached"],
        }
    }
}

/// Result of polling `$UT_HOME/run/local-update.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalUpdatePollOutcome {
    pub snapshot: LocalUpdateSnapshot,
    /// Set once when `auto_installed_sha` advances to a newly completed backend silent update.
    pub newly_auto_installed_sha: Option<String>,
}

/// Stateful client handle for reading `local-update.json` and launching detached updater actions.
#[derive(Debug, Clone)]
pub struct LocalUpdaterClient {
    state_path: PathBuf,
    default_script: Option<PathBuf>,
    running_commit: String,
    last_poll: Option<Instant>,
    last_mtime: Option<SystemTime>,
    last_len: Option<u64>,
    last_auto_installed: Option<String>,
}

impl LocalUpdaterClient {
    /// Discovers a local macOS/Linux self-built installation's updater state, returning `None`
    /// on Android, in test builds (`cfg(test)` / `test-guard`), or on machines without a local
    /// `ut-rs` updater installed.
    pub fn default_live() -> Option<Self> {
        if cfg!(any(
            test,
            feature = "test-guard",
            target_os = "android",
            target_os = "windows"
        )) {
            return None;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        let state_path = std::env::var_os("UT_LOCAL_UPDATE_STATE")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("UT_HOME")
                    .map(PathBuf::from)
                    .map(|p| p.join("run/local-update.json"))
            })
            .unwrap_or_else(|| home.join(".local/share/ut-rs/home/run/local-update.json"));
        let default_script = std::env::var_os("UT_LOCAL_UPDATER_SCRIPT")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share/ut-rs/bin/local-main-updater.sh"));
        let has_script = default_script.is_file();
        if !state_path.exists() && !has_script {
            return None;
        }
        Some(Self {
            state_path,
            default_script: has_script.then_some(default_script),
            running_commit: DESKTOP_BUILD_COMMIT.to_owned(),
            last_poll: None,
            last_mtime: None,
            last_len: None,
            last_auto_installed: None,
        })
    }

    /// Test-friendly constructor injecting an isolated state path, optional fake script, and commit.
    pub fn new_for_paths(
        state_path: PathBuf,
        default_script: Option<PathBuf>,
        running_commit: impl Into<String>,
    ) -> Self {
        Self {
            state_path,
            default_script,
            running_commit: running_commit.into(),
            last_poll: None,
            last_mtime: None,
            last_len: None,
            last_auto_installed: None,
        }
    }

    pub fn running_commit(&self) -> &str {
        &self.running_commit
    }

    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    /// Reads `local-update.json` when due (or immediately if `force`), returning `Some` only when
    /// the file changed since the last read.
    pub fn poll(
        &mut self,
        current_phase: Option<LocalUpdatePhase>,
        force: bool,
    ) -> Option<LocalUpdatePollOutcome> {
        let interval = if current_phase.is_some_and(LocalUpdatePhase::is_busy)
            || current_phase == Some(LocalUpdatePhase::WaitingIdle)
        {
            ACTIVE_POLL_INTERVAL
        } else {
            IDLE_POLL_INTERVAL
        };
        let now = Instant::now();
        if !force
            && self
                .last_poll
                .is_some_and(|prev| now.duration_since(prev) < interval)
        {
            return None;
        }
        self.last_poll = Some(now);

        let meta = std::fs::metadata(&self.state_path).ok()?;
        let mtime = meta.modified().ok();
        let len = Some(meta.len());
        if !force && mtime.is_some() && mtime == self.last_mtime && len == self.last_len {
            return None;
        }

        let raw = std::fs::read_to_string(&self.state_path).ok()?;
        let snapshot: LocalUpdateSnapshot = serde_json::from_str(&raw).ok()?;
        self.last_mtime = mtime;
        self.last_len = len;

        let mut newly_auto_installed_sha = None;
        if let Some(sha) = snapshot
            .auto_installed_sha
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            if self.last_auto_installed.is_none() {
                // Seed silently on startup so historic auto-installs don't spam a toast on boot.
                self.last_auto_installed = Some(sha.to_owned());
            } else if self.last_auto_installed.as_deref() != Some(sha) {
                self.last_auto_installed = Some(sha.to_owned());
                newly_auto_installed_sha = Some(sha.to_owned());
            }
        }

        Some(LocalUpdatePollOutcome {
            snapshot,
            newly_auto_installed_sha,
        })
    }

    /// Resolves and validates the updater script path (must be a regular existing file).
    pub fn resolve_script(&self, snap: Option<&LocalUpdateSnapshot>) -> Option<PathBuf> {
        let candidate = snap
            .and_then(|s| s.updater_script.as_deref())
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(|| self.default_script.clone().filter(|p| p.is_file()))?;
        Some(candidate)
    }

    /// Spawns a fixed allowlisted updater action in detached background mode.
    pub fn trigger(
        &mut self,
        action: LocalUpdateAction,
        snap: Option<&LocalUpdateSnapshot>,
    ) -> Result<(), String> {
        let script = self
            .resolve_script(snap)
            .ok_or_else(|| "未找到本机更新脚本 local-main-updater.sh".to_owned())?;
        let mut cmd = crate::platform::command_with_resolved_path("/usr/bin/env");
        cmd.arg("bash").arg(&script).args(action.cli_args());
        if let Some(repo) = snap
            .and_then(|s| s.repo_dir.as_deref())
            .filter(|s| !s.trim().is_empty() && Path::new(s).exists())
        {
            cmd.arg("--repo").arg(repo);
        }
        cmd.env("UT_LOCAL_UPDATE_STATE", &self.state_path);
        // Never pass inherited detach sentinels to the updater script; otherwise `--detached`
        // skips `nohup` reparenting and macOS `pkill` refuses to kill its own ancestor `UnTread`.
        cmd.env_remove("UT_LOCAL_UPDATER_DETACHED");
        cmd.env_remove("UT_LOCAL_DEPLOY_DETACHED");
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("无法启动本机更新脚本：{e}"))?;
        // Reap the short-lived `--detached` launcher in a background thread to avoid zombies.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        // Reset throttle so the next UI tick reads the updated phase promptly.
        self.last_poll = None;
        self.last_mtime = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn commit_matching_and_running_app_lag_detection() {
        assert!(is_concrete_sha("b282d139c9365fb26add1f417813a203a55a6e9a"));
        assert!(!is_concrete_sha("unknown"));
        assert!(commits_match(
            "b282d139",
            "b282d139c9365fb26add1f417813a203a55a6e9a"
        ));
        assert!(!commits_match("342571ee", "b282d139"));

        let mut snap = LocalUpdateSnapshot {
            phase: LocalUpdatePhase::UpToDate,
            remote_sha: Some("b282d139c9365fb26add1f417813a203a55a6e9a".into()),
            ..Default::default()
        };
        snap.installed_components.insert(
            "ut-app".into(),
            "b282d139c9365fb26add1f417813a203a55a6e9a".into(),
        );
        // Running older app binary detects restart-needed even when disk is up-to-date.
        assert_eq!(snap.effective_phase("ebdb6244"), LocalUpdatePhase::Ready);
        assert!(snap.is_app_restart_only("ebdb6244"));
        assert!(snap.should_show_sidebar_banner("ebdb6244", None));
        assert!(!snap.should_show_sidebar_banner("ebdb6244", Some("b282d139")));

        // Running the matching commit is cleanly up-to-date.
        assert_eq!(snap.effective_phase("b282d139"), LocalUpdatePhase::UpToDate);
        assert!(!snap.should_show_sidebar_banner("b282d139", None));
    }

    #[test]
    fn banner_respects_deferral_for_same_sha_but_resurfaces_on_newer_sha_or_busy() {
        let mut snap = LocalUpdateSnapshot {
            phase: LocalUpdatePhase::Ready,
            remote_sha: Some("aaaa1111aaaa1111".into()),
            behind_count: 2,
            pending_components: vec!["ut-app".into()],
            ..Default::default()
        };
        assert!(snap.should_show_sidebar_banner("00001111", None));
        assert!(!snap.should_show_sidebar_banner("00001111", Some("aaaa1111aaaa1111")));

        snap.phase = LocalUpdatePhase::WaitingIdle;
        snap.active_runs = 0;
        snap.active_runs_known = false;
        assert!(!snap.backend_is_known_idle());
        assert!(snap.sidebar_headline("00001111").contains("无法确认"));
        snap.active_runs_known = true;
        assert!(snap.backend_is_known_idle());
        // Newer commit on main resurfaces banner immediately.
        snap.remote_sha = Some("bbbb2222bbbb2222".into());
        assert!(snap.should_show_sidebar_banner("00001111", Some("aaaa1111aaaa1111")));
        // Active building always shows even for a previously deferred sha.
        snap.remote_sha = Some("aaaa1111aaaa1111".into());
        snap.phase = LocalUpdatePhase::Building;
        assert!(snap.should_show_sidebar_banner("00001111", Some("aaaa1111aaaa1111")));
    }

    #[test]
    fn poll_seeds_auto_installed_silently_then_reports_new_sha() {
        let dir = TempDir::new().unwrap();
        let state = dir.path().join("local-update.json");
        let first = LocalUpdateSnapshot {
            schema_version: 1,
            branch: "main".into(),
            phase: LocalUpdatePhase::UpToDate,
            remote_sha: Some("11111111".into()),
            auto_installed_sha: Some("11111111".into()),
            ..Default::default()
        };
        std::fs::write(&state, serde_json::to_string(&first).unwrap()).unwrap();

        let mut client = LocalUpdaterClient::new_for_paths(state.clone(), None, "11111111");
        let r1 = client.poll(None, true).expect("first poll loads snapshot");
        assert!(r1.newly_auto_installed_sha.is_none());

        let second = LocalUpdateSnapshot {
            auto_installed_sha: Some("22222222".into()),
            remote_sha: Some("22222222".into()),
            ..first
        };
        std::fs::write(&state, serde_json::to_string(&second).unwrap()).unwrap();
        let r2 = client.poll(None, true).expect("second poll loads snapshot");
        assert_eq!(r2.newly_auto_installed_sha.as_deref(), Some("22222222"));
    }

    #[test]
    fn default_live_is_blocked_in_test_builds() {
        assert!(LocalUpdaterClient::default_live().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn trigger_invokes_script_without_leaking_detach_sentinel() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new().unwrap();
        let state = dir.path().join("local-update.json");
        let out = dir.path().join("captured.txt");
        let script = dir.path().join("fake-updater.sh");
        std::fs::write(
            &script,
            format!(
                "#!/usr/bin/env bash\nprintf 'ARGS=%s\\nDETACHED=%s\\nDEPLOY=%s\\n' \"$*\" \"${{UT_LOCAL_UPDATER_DETACHED:-unset}}\" \"${{UT_LOCAL_DEPLOY_DETACHED:-unset}}\" > '{}'\n",
                out.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let mut client = LocalUpdaterClient::new_for_paths(state, Some(script), "1111aaaa");
        client
            .trigger(LocalUpdateAction::ApplyAppOnly, None)
            .expect("trigger succeeds");
        for _ in 0..50 {
            if out.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let body = std::fs::read_to_string(&out).expect("script output written");
        assert!(
            body.contains("ARGS=--apply --app-only --detached"),
            "{body}"
        );
        assert!(body.contains("DETACHED=unset"), "{body}");
        assert!(body.contains("DEPLOY=unset"), "{body}");
    }
}
