//! OS platform glue: keystore classification, `rfd` directory picker, G4 login-shell `$PATH`
//! resolution, and OS browser opening for external URLs and local HTML artifacts (12 §5.1, §7.2 G4).

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use thiserror::Error;

static RESOLVED_PROCESS_PATH: OnceLock<String> = OnceLock::new();

/// Default timeout for probing `$SHELL -lic env` on desktop GUI startup (12 §7.2 G4).
pub const DEFAULT_SHELL_PATH_TIMEOUT: Duration = Duration::from_secs(3);

/// Keystore backend classification; `PlaintextOrUnavailable` must always be rejected
/// (device keys never live in plaintext on disk).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeystoreBackend {
    MacOsKeychain,
    WindowsDpapi,
    LinuxSecretService,
    AndroidHardwareKeystore,
    PlaintextOrUnavailable,
}

impl KeystoreBackend {
    /// Hardware or OS-encrypted backends only; plaintext disk fallbacks are strictly forbidden.
    pub const fn can_hold_device_key(self) -> bool {
        !matches!(self, Self::PlaintextOrUnavailable)
    }
}

/// Errors opening external URLs or local HTML files in the system browser.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum BrowserOpenError {
    #[error("不允许打开不安全的链接：{0}")]
    UnsafeUrl(String),
    #[error("目标参数非法（禁止以 `-` 开头或含控制字符）：{0}")]
    InvalidTarget(String),
    #[error("只允许用系统浏览器打开本地 .html / .htm 文件：{0}")]
    NotHtmlFile(String),
    #[error("本地 HTML 文件路径必须是绝对路径：{0}")]
    NotAbsolutePath(String),
    #[error("本地 HTML 文件不存在：{0}")]
    FileNotFound(String),
    #[error("调起系统浏览器失败：{0}")]
    SpawnFailed(String),
    #[error("本机没有这个目录（可能在另一台机器上）：{0}")]
    DirectoryNotFound(String),
}

/// Returns `true` if `raw` carries a URL scheme (`scheme:...`) or `://`, excluding Windows
/// drive-letter prefixes like `C:\` or `C:/`.
pub fn has_url_scheme(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.contains("://") {
        return true;
    }
    let Some(colon) = trimmed.find(':') else {
        return false;
    };
    if colon == 1
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed[2..].starts_with(['\\', '/'])
    {
        return false;
    }
    colon >= 1
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[..colon]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// Validates an external URL via `ut_client` before handing off to OS browser/handler.
pub fn can_open_in_os_browser(url: &str) -> bool {
    ut_protocol::PROTOCOL_VERSION >= 1 && crate::is_safe_external_url(url)
}

/// Validates a target string passed to the OS opener (rejects empty, leading `-`, or control chars).
pub fn validate_opener_target(raw: &str) -> Result<&str, BrowserOpenError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.chars().any(char::is_control) {
        return Err(BrowserOpenError::InvalidTarget(raw.to_owned()));
    }
    Ok(trimmed)
}

/// Returns `true` if `raw` is a Windows extended-length local drive path (`\\?\<drive>:\...`),
/// as returned by `std::fs::canonicalize` on Windows, excluding `\\?\UNC\...` network shares.
pub fn is_windows_extended_local_drive_path(raw: &str) -> bool {
    let Some(rest) = raw.strip_prefix(r"\\?\") else {
        return false;
    };
    let bytes = rest.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\'
}

/// Returns `true` if `raw` is a UNC network path (`\\server\...`, `//server/...`, `\\?\UNC\...`)
/// or non-drive device namespace path (`\\.\...`, `\\?\Volume...`), while allowing local Windows
/// extended-length drive paths (`\\?\<drive>:\...`) (Round 4 #8).
pub fn is_rejected_unc_path(raw: &str) -> bool {
    if raw.starts_with("//") {
        return true;
    }
    if raw.starts_with(r"\\") {
        return !is_windows_extended_local_drive_path(raw);
    }
    false
}

/// Validates a local `.html` / `.htm` file path before opening in the OS browser (N10):
/// requires an absolute local filesystem path (no URL scheme / `://`, no UNC network share),
/// `.html`/`.htm` extension, and an existing regular file on disk.
pub fn validate_html_file_target(path: &Path) -> Result<String, BrowserOpenError> {
    let display = path.display().to_string();
    let target = validate_opener_target(&display)?;
    if has_url_scheme(target) || is_rejected_unc_path(target) {
        return Err(BrowserOpenError::UnsafeUrl(target.to_owned()));
    }
    if !path.is_absolute() {
        return Err(BrowserOpenError::NotAbsolutePath(display));
    }
    let is_html = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"));
    if !is_html {
        return Err(BrowserOpenError::NotHtmlFile(display));
    }
    if !path.is_file() {
        return Err(BrowserOpenError::FileNotFound(display));
    }
    Ok(target.to_owned())
}

/// Validates a project directory before showing it in the OS file manager: an absolute local path
/// (no URL scheme, no UNC share) of an existing directory.
pub fn validate_directory_target(path: &Path) -> Result<String, BrowserOpenError> {
    let display = path.display().to_string();
    let target = validate_opener_target(&display)?;
    if has_url_scheme(target) || is_rejected_unc_path(target) {
        return Err(BrowserOpenError::UnsafeUrl(target.to_owned()));
    }
    if !path.is_absolute() {
        return Err(BrowserOpenError::NotAbsolutePath(display));
    }
    if !path.is_dir() {
        return Err(BrowserOpenError::DirectoryNotFound(display));
    }
    Ok(target.to_owned())
}

/// Shows a local directory in the OS file manager (Finder, Explorer, the desktop's default).
pub fn open_directory_in_file_manager(path: &Path) -> Result<(), BrowserOpenError> {
    let validated = validate_directory_target(path)?;
    spawn_os_opener(&validated)
}

/// Opens a terminal window in a local directory (`open -a Terminal` on macOS, the desktop's
/// `x-terminal-emulator` on Linux, a `cmd` window on Windows).
pub fn open_directory_in_terminal(path: &Path) -> Result<(), BrowserOpenError> {
    let validated = validate_directory_target(path)?;
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("/usr/bin/open");
        c.args(["-a", "Terminal"]).arg(&validated);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = command_with_resolved_path("x-terminal-emulator");
        c.current_dir(&validated);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "cmd"]).current_dir(&validated);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    return Err(BrowserOpenError::SpawnFailed(format!(
        "当前平台不支持打开终端：{validated}"
    )));
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| BrowserOpenError::SpawnFailed(e.to_string()))
    }
}

/// Selects `path` in the OS file manager (`open -R` on macOS; the parent folder elsewhere).
pub fn reveal_in_file_manager(path: &Path) -> Result<(), BrowserOpenError> {
    let display = path.display().to_string();
    let target = validate_opener_target(&display)?;
    if has_url_scheme(target) || is_rejected_unc_path(target) {
        return Err(BrowserOpenError::UnsafeUrl(target.to_owned()));
    }
    if !path.is_absolute() {
        return Err(BrowserOpenError::NotAbsolutePath(display));
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("/usr/bin/open")
            .arg("-R")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| BrowserOpenError::SpawnFailed(e.to_string()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let dir = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        open_directory_in_file_manager(dir)
    }
}

/// Opens a validated external URL (`https://`, `http://`, `mailto:`) in the OS default browser.
pub fn open_in_os_browser(url: &str) -> Result<(), BrowserOpenError> {
    let target = validate_opener_target(url)?;
    if !can_open_in_os_browser(target) {
        return Err(BrowserOpenError::UnsafeUrl(url.to_owned()));
    }
    spawn_os_opener(target)
}

/// Opens a local `.html` / `.htm` file in the OS default browser (12 §5.1: never embed HTML in app).
///
/// Any target carrying a URL scheme or `://` is routed through [`open_in_os_browser`] so D3's
/// external URL whitelist always applies (N10).
pub fn open_html_file_in_os_browser(path: &Path) -> Result<(), BrowserOpenError> {
    let display = path.display().to_string();
    let target = validate_opener_target(&display)?;
    if has_url_scheme(target) {
        return open_in_os_browser(target);
    }
    let validated = validate_html_file_target(path)?;
    spawn_os_opener(&validated)
}

fn spawn_os_opener(target: &str) -> Result<(), BrowserOpenError> {
    let target = validate_opener_target(target)?;

    #[cfg(target_os = "windows")]
    {
        return crate::ffi::shell_execute_open(target).map_err(BrowserOpenError::SpawnFailed);
    }

    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("/usr/bin/open");
        c.arg(target);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = command_with_resolved_path("xdg-open");
        c.arg(target);
        c
    };
    #[cfg(target_os = "android")]
    {
        return crate::ffi::android_open_url(target).map_err(BrowserOpenError::SpawnFailed);
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows",
        target_os = "android"
    )))]
    return Err(BrowserOpenError::SpawnFailed(
        "当前平台不支持系统浏览器唤起".to_owned(),
    ));

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| BrowserOpenError::SpawnFailed(e.to_string()))
    }
}

/// Opens the native OS directory picker via `rfd` (12 §5.3 workaround for upstream nsh #4910).
///
/// On macOS, callers must invoke this on the main thread (e.g. via `nsh_core::prelude::run_on_main_thread`).
pub fn pick_directory(title: &str) -> Option<PathBuf> {
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    {
        rfd::FileDialog::new().set_title(title).pick_folder()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = title;
        None
    }
}

/// Opens the native OS multi-file picker via `rfd` (composer `📎`); same main-thread rule as
/// [`pick_directory`].
pub fn pick_files(title: &str) -> Vec<PathBuf> {
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    {
        rfd::FileDialog::new()
            .set_title(title)
            .pick_files()
            .unwrap_or_default()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = title;
        Vec::new()
    }
}

/// MIME type of a picked attachment, from its extension (the hub re-checks what it stores).
pub fn attachment_mime_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "html" | "htm" => "text/html",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// Result of the G4 login-shell `$PATH` probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellPathResult {
    /// Merged and deduplicated `PATH` string ready for spawning tools/editors.
    pub merged_path: String,
    /// True if `$SHELL -lic env` succeeded within the timeout; false if fallback was used.
    pub probed_login_shell: bool,
}

/// Resolves the full desktop user `$PATH` once on GUI startup via `$SHELL -lic env` with a
/// 3-second timeout and deterministic fallback (12 §7.2 G4).
pub fn resolve_login_shell_path() -> ShellPathResult {
    let fallback = std::env::var("PATH").unwrap_or_default();
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_owned());
    resolve_login_shell_path_with(&shell, DEFAULT_SHELL_PATH_TIMEOUT, &fallback)
}

/// Resolves the desktop login-shell `$PATH` (G4) and caches it in memory for child processes
/// spawned via [`command_with_resolved_path`] (`Command::env("PATH", ...)`).
///
/// Never mutates the current process's global environment (`set_var` is avoided per N11).
pub fn apply_login_shell_path_to_process() -> ShellPathResult {
    let res = resolve_login_shell_path();
    if !res.merged_path.is_empty() {
        let _ = RESOLVED_PROCESS_PATH.set(res.merged_path.clone());
    }
    res
}

/// Builds a [`Command`] with the cached G4 login-shell `PATH` injected via `Command::env("PATH", ...)`.
pub fn command_with_resolved_path(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    if let Some(resolved) = resolved_process_path() {
        cmd.env("PATH", resolved);
    }
    cmd
}

/// Returns the G4 login-shell `$PATH` previously applied via [`apply_login_shell_path_to_process`].
pub fn resolved_process_path() -> Option<&'static str> {
    RESOLVED_PROCESS_PATH.get().map(String::as_str)
}

/// Testable entry point for G4 login-shell `$PATH` resolution with explicit shell, timeout, and fallback.
pub fn resolve_login_shell_path_with(
    shell: &str,
    timeout: Duration,
    fallback_path: &str,
) -> ShellPathResult {
    #[cfg(not(unix))]
    {
        let _ = (shell, timeout);
        return ShellPathResult {
            merged_path: merge_paths(&[fallback_path]),
            probed_login_shell: false,
        };
    }

    #[cfg(unix)]
    {
        if shell.trim().is_empty() {
            return ShellPathResult {
                merged_path: merge_paths(&[fallback_path, DEFAULT_UNIX_FALLBACK_PATH]),
                probed_login_shell: false,
            };
        }
        match run_shell_env_with_timeout(shell, timeout) {
            Some(env_output) => {
                if let Some(probed) = parse_path_from_env_output(&env_output) {
                    ShellPathResult {
                        merged_path: merge_paths(&[
                            &probed,
                            fallback_path,
                            DEFAULT_UNIX_FALLBACK_PATH,
                        ]),
                        probed_login_shell: true,
                    }
                } else {
                    ShellPathResult {
                        merged_path: merge_paths(&[fallback_path, DEFAULT_UNIX_FALLBACK_PATH]),
                        probed_login_shell: false,
                    }
                }
            }
            None => ShellPathResult {
                merged_path: merge_paths(&[fallback_path, DEFAULT_UNIX_FALLBACK_PATH]),
                probed_login_shell: false,
            },
        }
    }
}

#[cfg(unix)]
const DEFAULT_UNIX_FALLBACK_PATH: &str =
    "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

#[cfg(unix)]
fn run_shell_env_with_timeout(shell: &str, timeout: Duration) -> Option<String> {
    let mut child = Command::new(shell)
        .args(["-lic", "env"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout.read_to_string(&mut buf);
        let _ = tx.send(buf);
    });

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };

    if !status.is_some_and(|s| s.success()) {
        return None;
    }
    let remaining = timeout.saturating_sub(start.elapsed());
    rx.recv_timeout(remaining).ok()
}

/// Extracts `PATH=...` from `env` output, ignoring any interactive login banners printed before it.
pub fn parse_path_from_env_output(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|line| line.strip_prefix("PATH="))
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
}

/// Merges multiple `PATH` strings in priority order while removing empty and duplicate entries.
pub fn merge_paths(sources: &[&str]) -> String {
    let sep = if cfg!(windows) { ';' } else { ':' };
    let mut seen = HashSet::new();
    let mut parts = Vec::new();
    for src in sources {
        for entry in src.split(sep) {
            let trimmed = entry.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                parts.push(trimmed.to_owned());
            }
        }
    }
    parts.join(&sep.to_string())
}

/// Default global desktop shortcut (`⌘⇧U` on macOS, `Ctrl+Shift+U` on Windows/Linux, 12 §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlobalHotkeySpec {
    pub label: &'static str,
}

impl GlobalHotkeySpec {
    pub const fn default_toggle() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self { label: "⌘⇧U" }
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self {
                label: "Ctrl+Shift+U",
            }
        }
    }
}

/// Live desktop global hotkey registration backed by `global-hotkey` (12 §5.1, §7.1).
///
/// Drops cleanly on shutdown; returns `Err` instead of panicking in headless/CI environments
/// without an OS windowing event loop.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub struct GlobalHotkeyHandle {
    _manager: global_hotkey::GlobalHotKeyManager,
    _hotkey: global_hotkey::hotkey::HotKey,
    pub id: u32,
    pub spec: GlobalHotkeySpec,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
impl GlobalHotkeyHandle {
    /// Registers the default global toggle shortcut (`⌘⇧U` / `Ctrl+Shift+U`).
    pub fn register_default_toggle() -> Result<Self, String> {
        use global_hotkey::GlobalHotKeyManager;
        use global_hotkey::hotkey::{Code, HotKey, Modifiers};

        let manager = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
        #[cfg(target_os = "macos")]
        let mods = Modifiers::META | Modifiers::SHIFT;
        #[cfg(not(target_os = "macos"))]
        let mods = Modifiers::CONTROL | Modifiers::SHIFT;

        let hotkey = HotKey::new(Some(mods), Code::KeyU);
        let id = hotkey.id();
        manager.register(hotkey).map_err(|e| e.to_string())?;
        Ok(Self {
            _manager: manager,
            _hotkey: hotkey,
            id,
            spec: GlobalHotkeySpec::default_toggle(),
        })
    }

    /// Installs a global callback invoked when the registered shortcut is pressed.
    pub fn on_pressed(hotkey_id: u32, callback: impl Fn() + Send + Sync + 'static) {
        global_hotkey::GlobalHotKeyEvent::set_event_handler(Some(
            move |ev: global_hotkey::GlobalHotKeyEvent| {
                if ev.id == hotkey_id && ev.state == global_hotkey::HotKeyState::Pressed {
                    callback();
                }
            },
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_merge_paths_deduplicates_preserving_priority() {
        let env_out =
            "MOTD welcome\nHOME=/Users/demo\nPATH=/opt/homebrew/bin:/usr/bin:/opt/homebrew/bin\n";
        let probed = parse_path_from_env_output(env_out).expect("PATH line");
        let merged = merge_paths(&[&probed, "/usr/bin:/custom/bin"]);
        assert_eq!(merged, "/opt/homebrew/bin:/usr/bin:/custom/bin");
    }

    #[test]
    fn missing_shell_falls_back_gracefully_g4() {
        let res = resolve_login_shell_path_with(
            "/nonexistent/shell-g4-test",
            Duration::from_millis(200),
            "/custom/fallback/bin",
        );
        assert!(!res.probed_login_shell);
        assert!(res.merged_path.contains("/custom/fallback/bin"));
    }

    #[cfg(unix)]
    #[test]
    fn slow_shell_times_out_and_uses_fallback_g4() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("tempdir");
        let script = dir.path().join("slow-shell.sh");
        std::fs::write(&script, "#!/bin/sh\nsleep 5\n").expect("write");
        let mut perms = std::fs::metadata(&script).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).expect("chmod");

        let start = Instant::now();
        let res = resolve_login_shell_path_with(
            script.to_str().expect("utf8"),
            Duration::from_millis(120),
            "/fallback/only",
        );
        assert!(!res.probed_login_shell);
        assert!(res.merged_path.contains("/fallback/only"));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    /// Regression Round 3 #9: if the shell exits 0 immediately while a background child keeps
    /// stdout open, `recv_timeout` MUST bound the pipe read instead of hanging until the child exits.
    #[cfg(unix)]
    #[test]
    fn shell_with_leaked_stdout_fd_respects_timeout_g4() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("tempdir");
        let script = dir.path().join("orphan-fd-shell.sh");
        std::fs::write(&script, "#!/bin/sh\n(sleep 5) &\nexit 0\n").expect("write");
        let mut perms = std::fs::metadata(&script).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).expect("chmod");

        let start = Instant::now();
        let res = resolve_login_shell_path_with(
            script.to_str().expect("utf8"),
            Duration::from_millis(150),
            "/fallback/orphan",
        );
        let elapsed = start.elapsed();
        assert!(!res.probed_login_shell);
        assert!(res.merged_path.contains("/fallback/orphan"));
        assert!(
            elapsed < Duration::from_secs(2),
            "pipe read hung for {elapsed:?} despite 150ms timeout"
        );
    }

    #[test]
    fn html_browser_opener_rejects_non_html_files_and_leading_dash_or_unsafe_schemes() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let existing_html = dir.path().join("audit.html");
        std::fs::write(&existing_html, "<html><body>ok</body></html>").expect("write html");
        let existing_md = dir.path().join("readme.md");
        std::fs::write(&existing_md, "# hi").expect("write md");
        let missing_html = dir.path().join("missing.html");

        assert!(matches!(
            open_html_file_in_os_browser(&existing_md),
            Err(BrowserOpenError::NotHtmlFile(_))
        ));
        assert!(matches!(
            open_html_file_in_os_browser(Path::new("-a/Evil.html")),
            Err(BrowserOpenError::InvalidTarget(_))
        ));
        assert!(matches!(
            open_html_file_in_os_browser(Path::new("relative/report.html")),
            Err(BrowserOpenError::NotAbsolutePath(_))
        ));
        assert!(matches!(
            open_html_file_in_os_browser(&missing_html),
            Err(BrowserOpenError::FileNotFound(_))
        ));
        // Any scheme or `://` routes to external URL D3 whitelist (disallowed schemes fail).
        assert!(matches!(
            open_html_file_in_os_browser(Path::new("file:///etc/passwd.html")),
            Err(BrowserOpenError::UnsafeUrl(_))
        ));
        assert!(matches!(
            open_html_file_in_os_browser(Path::new("smb://evil.invalid/share/a.html")),
            Err(BrowserOpenError::UnsafeUrl(_))
        ));
        assert!(matches!(
            open_html_file_in_os_browser(Path::new("javascript:alert(1)//a.html")),
            Err(BrowserOpenError::UnsafeUrl(_))
        ));
        assert!(matches!(
            open_in_os_browser("javascript:alert(1)"),
            Err(BrowserOpenError::UnsafeUrl(_))
        ));
        assert!(matches!(
            open_in_os_browser("file:///etc/passwd"),
            Err(BrowserOpenError::UnsafeUrl(_))
        ));
        assert!(matches!(
            open_in_os_browser("-a https://example.invalid"),
            Err(BrowserOpenError::InvalidTarget(_))
        ));
        assert!(matches!(
            open_in_os_browser("https://example.invalid\n--flag"),
            Err(BrowserOpenError::InvalidTarget(_))
        ));
        // UNC network paths (`\\server\share\...`, `//server/share/...`, `\\?\UNC\...`) are rejected,
        // while Windows extended-length local drive paths (`\\?\C:\...`) are allowed (Round 4 #8).
        assert!(matches!(
            validate_html_file_target(Path::new(r"\\evil-host\share\audit.html")),
            Err(BrowserOpenError::UnsafeUrl(_))
        ));
        assert!(matches!(
            validate_html_file_target(Path::new(r"\\?\UNC\evil-host\share\audit.html")),
            Err(BrowserOpenError::UnsafeUrl(_))
        ));
        assert!(matches!(
            validate_html_file_target(Path::new("//evil-host/share/audit.html")),
            Err(BrowserOpenError::UnsafeUrl(_))
        ));
        assert!(matches!(
            validate_html_file_target(Path::new(r"\\.\C:\reports\audit.html")),
            Err(BrowserOpenError::UnsafeUrl(_))
        ));
        assert!(is_windows_extended_local_drive_path(
            r"\\?\C:\reports\audit.html"
        ));
        assert!(!is_rejected_unc_path(r"\\?\C:\reports\audit.html"));
        assert!(!matches!(
            validate_html_file_target(Path::new(r"\\?\C:\reports\audit.html")),
            Err(BrowserOpenError::UnsafeUrl(_))
        ));
        #[cfg(target_os = "windows")]
        {
            let canon = std::fs::canonicalize(&existing_html).expect("canonicalize");
            assert!(validate_html_file_target(&canon).is_ok());
        }
        // Existing absolute .html file passes local validation; Windows drive prefix is not a URL scheme.
        assert!(validate_html_file_target(&existing_html).is_ok());
        assert!(!has_url_scheme(r"C:\reports\audit.html"));
        assert!(has_url_scheme("https://example.invalid/audit.html"));
        assert!(has_url_scheme("custom+scheme:foo.html"));
    }
}
