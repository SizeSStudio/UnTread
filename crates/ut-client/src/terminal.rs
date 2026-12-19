//! Built-in desktop PTY terminal engine (`portable-pty` + `vt100`, 12 §9.1).
//!
//! UI-agnostic session manager owned by `ut-client`:
//! - Spawns a real OS PTY running the user's login shell (or an explicit command in tests) scoped
//!   to the active project's local working directory.
//! - Scrubs any UnTread secret environment variables before spawning the shell.
//! - Parses ANSI / xterm-256color escape sequences in a dedicated reader thread into a bounded
//!   `vt100::Parser` screen buffer with scrollback.
//! - Guarantees child process cleanup on `Drop` so closing the drawer or app never leaves orphan
//!   shells behind.

#![cfg(not(target_os = "android"))]

use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Default scrollback lines retained per terminal session.
pub const DEFAULT_SCROLLBACK_LINES: usize = 2000;
/// Default terminal dimensions when opened in the desktop drawer.
pub const DEFAULT_ROWS: u16 = 24;
pub const DEFAULT_COLS: u16 = 100;

/// Compact ANSI color representation ready for any UI renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermColor {
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl From<vt100::Color> for TermColor {
    fn from(c: vt100::Color) -> Self {
        match c {
            vt100::Color::Default => Self::Default,
            vt100::Color::Idx(i) => Self::Indexed(i),
            vt100::Color::Rgb(r, g, b) => Self::Rgb(r, g, b),
        }
    }
}

/// A run of identically styled characters on one terminal row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSpan {
    pub text: String,
    pub fg: TermColor,
    pub bg: TermColor,
    pub bold: bool,
    pub dim: bool,
    pub underline: bool,
    pub inverse: bool,
}

/// One rendered row of the terminal screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRow {
    pub spans: Vec<TerminalSpan>,
    pub plain: String,
}

/// Immutable snapshot of the live terminal viewport for `ut-app` rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub rows: Vec<TerminalRow>,
    pub size: (u16, u16),
    pub cursor: (u16, u16),
    pub cursor_visible: bool,
    pub cwd: PathBuf,
    pub shell: String,
    pub exited: Option<i32>,
    pub scrollback_len: usize,
    pub scroll_offset: usize,
    /// Monotonic revision bumped whenever output arrives or state changes.
    pub revision: u64,
}

/// Maximum raw PTY bytes buffered between UI drains (~512 KiB).
const MAX_RAW_BUFFER_BYTES: usize = 512 * 1024;

/// Active embedded PTY session. Dropping kills the child shell cleanly.
pub struct TerminalSession {
    cwd: PathBuf,
    shell: String,
    parser: Arc<Mutex<vt100::Parser>>,
    raw_out: Arc<Mutex<Vec<u8>>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    child: Mutex<Option<Box<dyn Child + Send + Sync>>>,
    exited: Arc<AtomicBool>,
    exit_code: Arc<AtomicI32>,
    revision: Arc<AtomicU64>,
    _reader: JoinHandle<()>,
}

impl std::fmt::Debug for TerminalSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalSession")
            .field("cwd", &self.cwd)
            .field("shell", &self.shell)
            .field("exited", &self.exited.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// Resolves the user's preferred interactive shell on desktop OSes.
pub fn default_shell() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMSPEC").unwrap_or_else(|_| "powershell.exe".to_owned())
    }
    #[cfg(not(windows))]
    {
        if let Ok(sh) = std::env::var("SHELL")
            && !sh.trim().is_empty()
            && Path::new(&sh).is_file()
        {
            return sh;
        }
        for candidate in ["/bin/zsh", "/bin/bash", "/bin/sh"] {
            if Path::new(candidate).is_file() {
                return candidate.to_owned();
            }
        }
        "/bin/sh".to_owned()
    }
}

fn build_safe_command(program: &str, args: &[String], cwd: &Path) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(program);
    for a in args {
        cmd.arg(a);
    }
    cmd.cwd(cwd);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    // Scrub hub / deployment secret env vars (aligned with `ut-hub/src/boot/secrets.rs`).
    for key in [
        "FEISHU_APP_SECRET",
        "FCM_PRIVATE_KEY",
        "RELAY_TOKEN",
        "RELAY_REMOTE_TOKEN",
        "RUSTFS_ACCESS_KEY",
        "RUSTFS_SECRET_KEY",
        "UT_S3_ACCESS_KEY",
        "UT_S3_SECRET_KEY",
        "UT_VAULT_PERSONAL_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

impl TerminalSession {
    /// Spawns a new interactive login shell PTY in `cwd` (falling back to `$HOME` if missing).
    pub fn spawn_shell(cwd: Option<&Path>, rows: u16, cols: u16) -> Result<Self, String> {
        let shell = default_shell();
        let resolved_cwd = cwd
            .filter(|p| p.is_dir())
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        #[cfg(not(windows))]
        let args = vec!["-l".to_owned()];
        #[cfg(windows)]
        let args: Vec<String> = Vec::new();
        Self::spawn_command(&shell, &args, &resolved_cwd, rows, cols)
    }

    /// Spawns an explicit command inside a PTY (used by tests and custom runners).
    pub fn spawn_command(
        program: &str,
        args: &[String],
        cwd: &Path,
        rows: u16,
        cols: u16,
    ) -> Result<Self, String> {
        let rows = rows.max(4);
        let cols = cols.max(20);
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("打开终端 PTY 失败：{e}"))?;

        let cmd = build_safe_command(program, args, cwd);
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("启动终端进程失败：{e}"))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("读取终端输出失败：{e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("打开终端输入失败：{e}"))?;

        let rows_nz = NonZeroU16::new(rows).unwrap_or(NonZeroU16::MIN);
        let cols_nz = NonZeroU16::new(cols).unwrap_or(NonZeroU16::MIN);
        let parser = Arc::new(Mutex::new(vt100::Parser::new(
            rows_nz,
            cols_nz,
            DEFAULT_SCROLLBACK_LINES,
        )));
        let exited = Arc::new(AtomicBool::new(false));
        let exit_code = Arc::new(AtomicI32::new(0));
        let revision = Arc::new(AtomicU64::new(1));
        let raw_out = Arc::new(Mutex::new(Vec::<u8>::new()));

        let parser_bg = Arc::clone(&parser);
        let raw_bg = Arc::clone(&raw_out);
        let rev_bg = Arc::clone(&revision);
        let reader_handle = std::thread::Builder::new()
            .name("ut-terminal-pty".into())
            .spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut p) = parser_bg.lock() {
                                p.process(&buf[..n]);
                            }
                            if let Ok(mut raw) = raw_bg.lock() {
                                raw.extend_from_slice(&buf[..n]);
                                if raw.len() > MAX_RAW_BUFFER_BYTES {
                                    let drop_n = raw.len() - MAX_RAW_BUFFER_BYTES;
                                    raw.drain(..drop_n);
                                }
                            }
                            rev_bg.fetch_add(1, Ordering::Release);
                        }
                        Err(_) => break,
                    }
                }
                // Bump revision on EOF so UI polls `try_wait()` for the authoritative exit code.
                rev_bg.fetch_add(1, Ordering::Release);
            })
            .map_err(|e| format!("启动终端读取线程失败：{e}"))?;

        Ok(Self {
            cwd: cwd.to_path_buf(),
            shell: program.to_owned(),
            parser,
            raw_out,
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            child: Mutex::new(Some(child)),
            exited,
            exit_code,
            revision,
            _reader: reader_handle,
        })
    }

    /// Writes raw bytes (keystrokes, escape sequences, pasted text) to the PTY stdin.
    pub fn write_bytes(&self, bytes: &[u8]) -> Result<(), String> {
        let mut w = self
            .writer
            .lock()
            .map_err(|_| "终端输入锁异常".to_owned())?;
        w.write_all(bytes)
            .map_err(|e| format!("写入终端失败：{e}"))?;
        let _ = w.flush();
        Ok(())
    }

    /// Drains all unread raw PTY output bytes for direct feeding into `nsh_base::TerminalApi`.
    pub fn drain_raw_output(&self) -> Vec<u8> {
        match self.raw_out.lock() {
            Ok(mut buf) if !buf.is_empty() => std::mem::take(&mut *buf),
            _ => Vec::new(),
        }
    }

    /// Resolved working directory of this PTY session.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Shell binary path launched for this PTY session.
    pub fn shell(&self) -> &str {
        &self.shell
    }

    /// Non-blocking exit check; returns `Some(exit_code)` once the child shell has terminated.
    pub fn exit_status(&self) -> Option<i32> {
        if self.exited.load(Ordering::Acquire) {
            return Some(self.exit_code.load(Ordering::Acquire));
        }
        if let Ok(mut guard) = self.child.lock()
            && let Some(child) = guard.as_mut()
            && let Ok(Some(status)) = child.try_wait()
        {
            let code = status.exit_code() as i32;
            self.exit_code.store(code, Ordering::Release);
            self.exited.store(true, Ordering::Release);
            return Some(code);
        }
        None
    }

    /// Writes UTF-8 text to the PTY stdin.
    pub fn write_str(&self, text: &str) -> Result<(), String> {
        self.write_bytes(text.as_bytes())
    }

    /// Sends a command line followed by carriage return.
    pub fn run_line(&self, line: &str) -> Result<(), String> {
        let mut buf = Vec::with_capacity(line.len() + 1);
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\r');
        self.write_bytes(&buf)
    }

    /// Sends Ctrl-C (`0x03`) to interrupt the foreground job.
    pub fn send_ctrl_c(&self) -> Result<(), String> {
        self.write_bytes(&[0x03])
    }

    /// Resizes both the OS PTY and the `vt100` virtual screen.
    pub fn resize(&self, rows: u16, cols: u16) -> Result<(), String> {
        let rows = rows.max(4);
        let cols = cols.max(20);
        if let Ok(m) = self.master.lock() {
            m.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("调整终端尺寸失败：{e}"))?;
        }
        if let Ok(mut p) = self.parser.lock() {
            let rows_nz = NonZeroU16::new(rows).unwrap_or(NonZeroU16::MIN);
            let cols_nz = NonZeroU16::new(cols).unwrap_or(NonZeroU16::MIN);
            p.set_size(rows_nz, cols_nz);
        }
        self.revision.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// Adjusts viewport scrollback offset (`0` = live bottom).
    pub fn set_scrollback(&self, offset: usize) {
        if let Ok(mut p) = self.parser.lock() {
            p.screen_mut().set_scrollback(offset);
        }
        self.revision.fetch_add(1, Ordering::Release);
    }

    /// Clears scrollback buffer and sends Ctrl-L to redraw the shell prompt.
    pub fn clear(&self) {
        if let Ok(mut p) = self.parser.lock() {
            p.screen_mut().clear_scrollback();
        }
        let _ = self.write_bytes(&[0x0c]);
        self.revision.fetch_add(1, Ordering::Release);
    }

    /// Polls child exit status without blocking.
    fn poll_exit(&self) -> Option<i32> {
        if let Ok(mut slot) = self.child.lock()
            && let Some(child) = slot.as_mut()
            && let Ok(Some(status)) = child.try_wait()
        {
            let code = status.exit_code() as i32;
            self.exit_code.store(code, Ordering::Release);
            self.exited.store(true, Ordering::Release);
            return Some(code);
        }
        if self.exited.load(Ordering::Acquire) {
            Some(self.exit_code.load(Ordering::Acquire))
        } else {
            None
        }
    }

    /// Current revision counter (cheap poll check for UI refresh).
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Returns a styled snapshot of the current terminal viewport.
    pub fn snapshot(&self) -> TerminalSnapshot {
        let exited = self.poll_exit();
        let revision = self.revision.load(Ordering::Acquire);
        let Ok(p) = self.parser.lock() else {
            return TerminalSnapshot {
                rows: Vec::new(),
                size: (DEFAULT_ROWS, DEFAULT_COLS),
                cursor: (0, 0),
                cursor_visible: false,
                cwd: self.cwd.clone(),
                shell: self.shell.clone(),
                exited,
                scrollback_len: 0,
                scroll_offset: 0,
                revision,
            };
        };
        let screen = p.screen();
        let (rows_nz, cols_nz) = screen.size();
        let num_rows = rows_nz.get();
        let num_cols = cols_nz.get();
        let mut rows = Vec::with_capacity(num_rows as usize);

        for r in 0..num_rows {
            let mut spans: Vec<TerminalSpan> = Vec::new();
            let mut plain = String::with_capacity(num_cols as usize);
            for c in 0..num_cols {
                let Some(cell) = screen.cell(r, c) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let ch = if cell.has_contents() {
                    cell.contents()
                } else {
                    " "
                };
                plain.push_str(ch);
                let fg = TermColor::from(cell.fgcolor());
                let bg = TermColor::from(cell.bgcolor());
                let bold = cell.bold();
                let dim = cell.dim();
                let underline = cell.underline();
                let inverse = cell.inverse();
                if let Some(last) = spans.last_mut()
                    && last.fg == fg
                    && last.bg == bg
                    && last.bold == bold
                    && last.dim == dim
                    && last.underline == underline
                    && last.inverse == inverse
                {
                    last.text.push_str(ch);
                } else {
                    spans.push(TerminalSpan {
                        text: ch.to_owned(),
                        fg,
                        bg,
                        bold,
                        dim,
                        underline,
                        inverse,
                    });
                }
            }
            // Trim trailing unstyled whitespace for compact rendering.
            let plain_trimmed = plain.trim_end().to_owned();
            while let Some(last) = spans.last_mut() {
                if last.bg == TermColor::Default && !last.inverse && !last.underline {
                    let trimmed_len = last.text.trim_end().len();
                    if trimmed_len == 0 {
                        spans.pop();
                        continue;
                    }
                    last.text.truncate(trimmed_len);
                }
                break;
            }
            rows.push(TerminalRow {
                spans,
                plain: plain_trimmed,
            });
        }

        TerminalSnapshot {
            rows,
            size: (num_rows, num_cols),
            cursor: screen.cursor_position(),
            cursor_visible: !screen.hide_cursor() && exited.is_none(),
            cwd: self.cwd.clone(),
            shell: self.shell.clone(),
            exited,
            scrollback_len: screen.scrollback_len(),
            scroll_offset: screen.scrollback(),
            revision,
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let taken = self.child.lock().ok().and_then(|mut slot| slot.take());
        if let Some(child) = taken {
            // Move both `kill()` (which sleeps up to 200ms in portable-pty on Unix) and `wait()`
            // onto a tiny detached reaper thread so dropping the terminal never stalls the UI.
            let slot = Arc::new(Mutex::new(Some(child)));
            let slot_bg = Arc::clone(&slot);
            if std::thread::Builder::new()
                .name("ut-terminal-reap".into())
                .spawn(move || {
                    if let Some(mut child) = slot_bg.lock().ok().and_then(|mut s| s.take()) {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                })
                .is_err()
                && let Some(mut child) = slot.lock().ok().and_then(|mut s| s.take())
            {
                let _ = child.kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn spawns_real_pty_parses_ansi_output_and_resizes_cleanly() {
        let dir = std::env::temp_dir();
        #[cfg(windows)]
        let (prog, args) = (
            "cmd.exe",
            vec!["/C".to_owned(), "echo HELLO_UT_PTY".to_owned()],
        );
        #[cfg(not(windows))]
        let (prog, args) = (
            "/bin/sh",
            vec![
                "-c".to_owned(),
                "printf '\\033[1;32mHELLO_UT_PTY\\033[0m\\n'".to_owned(),
            ],
        );

        let term = TerminalSession::spawn_command(prog, &args, &dir, 12, 80)
            .expect("PTY spawns cleanly");
        term.resize(16, 90).expect("resize succeeds");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_text = false;
        let mut saw_styled = false;
        while Instant::now() < deadline {
            let snap = term.snapshot();
            if snap.rows.iter().any(|r| r.plain.contains("HELLO_UT_PTY")) {
                saw_text = true;
                saw_styled = snap.rows.iter().any(|r| {
                    r.spans
                        .iter()
                        .any(|s| s.text.contains("HELLO_UT_PTY") && s.bold)
                });
                if snap.exited.is_some() {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(saw_text, "expected HELLO_UT_PTY in vt100 snapshot");
        #[cfg(not(windows))]
        assert!(saw_styled, "expected ANSI bold attribute parsed by vt100");
        assert_eq!(term.snapshot().size, (16, 90));
    }

    #[cfg(not(windows))]
    #[test]
    fn reports_nonzero_exit_code_accurately_without_eof_race() {
        let dir = std::env::temp_dir();
        let term = TerminalSession::spawn_command(
            "/bin/sh",
            &["-c".to_owned(), "echo FAILING && exit 7".to_owned()],
            &dir,
            8,
            60,
        )
        .expect("PTY spawns cleanly");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut code = None;
        while Instant::now() < deadline {
            if let Some(c) = term.snapshot().exited {
                code = Some(c);
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(code, Some(7), "expected exact non-zero exit code 7");
    }
}
