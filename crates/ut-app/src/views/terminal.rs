//! S3 + Wave D interactive embedded PTY terminal drawer (`⌘J`, 12 §9.1).
//!
//! Powered by `nsh_base::terminal()` (`VtEmulator` on `vte`) wired directly to `ut-client`'s real
//! OS PTY (`portable-pty`): full interactive keyboard (Tab, arrows, Ctrl-C, IME, selection, Vim,
//! and native `agy --resume` / `claude --resume` / `codex resume` CLI takeover).
//!
//! The workbench owns the shell. Hiding the drawer stops UI polling without killing a running job.

use nsh_core::prelude::*;

use crate::store::AppStore;
use crate::ui;

/// Drawer heights (`标准` / `加高`).
const HEIGHT_STANDARD: f32 = 260.0;
const HEIGHT_TALL: f32 = 420.0;

pub(crate) fn terminal_drawer(store: AppStore) -> AnyElement {
    let tall = signal(false);
    #[cfg(not(target_os = "android"))]
    let term = desktop::Term::new(store);
    when(
        move || store.read(|app| app.terminal_open),
        move || {
            #[cfg(not(target_os = "android"))]
            let body = desktop::drawer_body(term, tall);
            #[cfg(target_os = "android")]
            let body = drawer_body(store, tall);
            view()
                .test_id("terminal-drawer")
                .h(move || {
                    px(if tall.get() {
                        HEIGHT_TALL
                    } else {
                        HEIGHT_STANDARD
                    })
                })
                .w_full()
                .flex_shrink_0()
                .border_t_1()
                .border_color(ui::border_color)
                .bg(ui::sidebar_bg)
                .child(body)
        },
    )
    .into_element()
}

#[cfg(target_os = "android")]
fn drawer_body(store: AppStore, _tall: Signal<bool>) -> AnyElement {
    view()
        .flex_1()
        .p_4()
        .gap_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("内置终端")
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg),
                )
                .child(ui::controls::quiet_button(
                    "terminal-close-btn",
                    "收起",
                    || false,
                    || false,
                    move || store.close_terminal(),
                )),
        )
        .child(
            text("手机上不提供内置终端，请在电脑上打开。")
                .test_id("terminal-unsupported")
                .text_xs()
                .text_color(ui::muted_fg),
        )
        .into_element()
}

#[cfg(not(target_os = "android"))]
mod desktop {
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::time::Duration;

    use nsh_base::{Terminal, TerminalApi, TerminalEvent, terminal};
    use nsh_core::prelude::*;
    use ut_client::terminal::{DEFAULT_COLS, DEFAULT_ROWS, TerminalSession};

    use crate::store::AppStore;
    use crate::ui::{
        self,
        controls::{pill_badge, quiet_button, quiet_button_with_tooltip},
        icons::{Icon, icon},
    };

    /// Cadence for draining raw PTY bytes into `nsh_base::TerminalApi`.
    const POLL_PERIOD: Duration = Duration::from_millis(32);
    /// Bounded raw byte history replayed into a newly mounted `nsh_base::Terminal` when the drawer
    /// is closed and reopened so screen & scrollback survive toggles.
    const MAX_HISTORY_BYTES: usize = 64 * 1024;

    /// Terminal state owned by the workbench so closing the drawer preserves running processes.
    #[derive(Clone, Copy)]
    pub(super) struct Term {
        store: AppStore,
        /// Dropping the session kills and reaps its shell (`TerminalSession: Drop`).
        session: Stored<Option<TerminalSession>>,
        /// Ref to the currently mounted `nsh_base::Terminal` component.
        term_ref: Stored<Option<ComponentRef<Terminal>>>,
        cwd_label: Signal<String>,
        shell_label: Signal<String>,
        title_label: Signal<Option<String>>,
        exited: Signal<Option<i32>>,
        running: Signal<bool>,
        error: Signal<Option<String>>,
        /// Current PTY grid (rows, cols) reported by `nsh_base::Terminal`.
        dims: Stored<(u16, u16)>,
        /// Bytes accumulated while the drawer was closed or before the component mounted.
        backlog: Stored<Vec<u8>>,
        /// Rolling history replayed into the emulator whenever the drawer remounts.
        history: Stored<Vec<u8>>,
    }

    impl Term {
        pub(super) fn new(store: AppStore) -> Self {
            let session = stored(None);
            cleanup(move || {
                session.try_with(Option::take);
            });
            Self {
                store,
                session,
                term_ref: stored(None),
                cwd_label: signal(String::new()),
                shell_label: signal(String::new()),
                title_label: signal(None),
                exited: signal(None),
                running: signal(false),
                error: signal(None),
                dims: stored((DEFAULT_ROWS, DEFAULT_COLS)),
                backlog: stored(Vec::new()),
                history: stored(Vec::new()),
            }
        }

        fn spawn_in(self, cwd_override: Option<PathBuf>, initial_cmd: Option<String>) {
            drop(self.session.replace(None));
            self.backlog.with(Vec::clear);
            self.history.with(Vec::clear);
            self.title_label.set(None);
            self.exited.set(None);
            if let Some(api) = self.current_api() {
                api.reset();
            }
            let cwd = cwd_override.or_else(|| self.store.active_terminal_cwd());
            let (rows, cols) = self.dims.get();
            match TerminalSession::spawn_shell(cwd.as_deref(), rows, cols) {
                Ok(session) => {
                    self.cwd_label.set(abbreviate_home(session.cwd()));
                    self.shell_label.set(shell_name(session.shell()));
                    self.running.set(true);
                    self.error.set(None);
                    if let Some(cmd) = initial_cmd {
                        let _ = session.run_line(&cmd);
                    }
                    self.session.replace(Some(session));
                    if let Some(api) = self.current_api() {
                        api.focus();
                    }
                }
                Err(err) => {
                    self.running.set(false);
                    self.error.set(Some(err));
                }
            }
        }

        fn spawn(self) {
            self.spawn_in(None, None);
        }

        fn current_api(self) -> Option<Rc<TerminalApi>> {
            self.term_ref
                .with(|r| r.as_ref().and_then(|c| c.api::<TerminalApi>()))
        }

        fn poll(self) {
            if self
                .store
                .read_untracked(|app| app.terminal_pending_command.is_some())
                && let Some((cwd, cmd)) = self.store.take_pending_terminal_command()
            {
                self.spawn_in(cwd, Some(cmd));
            }
            let (chunk, exit_code) = self.session.with(|slot| match slot.as_ref() {
                Some(session) => (session.drain_raw_output(), session.exit_status()),
                None => (Vec::new(), None),
            });
            if !chunk.is_empty() {
                self.history.with(|hist| {
                    hist.extend_from_slice(&chunk);
                    if hist.len() > MAX_HISTORY_BYTES {
                        let drop_n = hist.len() - MAX_HISTORY_BYTES;
                        hist.drain(..drop_n);
                    }
                });
                if let Some(api) = self.current_api() {
                    let pending = self.backlog.with(std::mem::take);
                    if !pending.is_empty() {
                        api.write_bytes(&pending);
                    }
                    api.write_bytes(&chunk);
                } else {
                    self.backlog.with(|buf| {
                        buf.extend_from_slice(&chunk);
                        if buf.len() > 256 * 1024 {
                            let drop_n = buf.len() - 256 * 1024;
                            buf.drain(..drop_n);
                        }
                    });
                }
            } else if let Some(api) = self.current_api() {
                let pending = self.backlog.with(std::mem::take);
                if !pending.is_empty() {
                    api.write_bytes(&pending);
                }
            }
            if let Some(code) = exit_code {
                if self.exited.get_untracked() != Some(code) {
                    self.exited.set(Some(code));
                }
                if self.running.get_untracked() {
                    self.running.set(false);
                }
            }
        }

        fn write_raw(self, bytes: &[u8]) {
            let mut failed = None;
            self.session.with(|slot| {
                if let Some(session) = slot.as_ref()
                    && let Err(err) = session.write_bytes(bytes)
                {
                    failed = Some(err);
                }
            });
            if let Some(err) = failed {
                self.error.set(Some(err));
            }
        }

        fn resize_grid(self, rows: u16, cols: u16) {
            let rows = rows.clamp(4, 200);
            let cols = cols.clamp(20, 400);
            if self.dims.get() == (rows, cols) {
                return;
            }
            self.dims.replace((rows, cols));
            self.session.with(|slot| {
                if let Some(session) = slot.as_ref() {
                    let _ = session.resize(rows, cols);
                }
            });
        }
    }

    pub(super) fn drawer_body(term: Term, tall: Signal<bool>) -> AnyElement {
        let term_ref = component_ref::<Terminal>();
        term.term_ref.replace(Some(term_ref));
        cleanup(move || {
            term.term_ref.replace(None);
        });
        if let Some((cwd, cmd)) = term.store.take_pending_terminal_command() {
            term.spawn_in(cwd, Some(cmd));
        } else if term.session.with(|s| s.is_none()) {
            term.spawn();
        } else {
            // Replay recent PTY bytes so reopening the drawer restores the live screen immediately.
            let replay = term.history.with(|h| h.clone());
            if !replay.is_empty() {
                term.backlog.with(|buf| {
                    let existing = std::mem::take(buf);
                    buf.extend_from_slice(&replay);
                    buf.extend_from_slice(&existing);
                });
            }
            term.poll();
        }
        set_interval(POLL_PERIOD, move || term.poll());

        view()
            .flex_1()
            .min_h(px(0.0))
            .child(header(term, tall))
            .child(screen(term, term_ref))
            .into_element()
    }

    fn header(term: Term, tall: Signal<bool>) -> impl IntoElement {
        let status = computed(move || {
            if term.error.with(Option::is_some) {
                "未启动".to_owned()
            } else if let Some(code) = term.exited.get() {
                if code == 0 {
                    "已结束".to_owned()
                } else {
                    format!("已结束 · {code}")
                }
            } else if term.running.get() {
                "运行中".to_owned()
            } else {
                "启动中".to_owned()
            }
        });
        let running = move || term.running.get();

        view()
            .test_id("terminal-header")
            .flex_row()
            .items_center()
            .justify_between()
            .gap_3()
            .h(px(38.0))
            .px_3()
            .border_b_1()
            .border_color(ui::border_color)
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(icon(Icon::Terminal, 14.0, ui::muted_fg))
                    .child(
                        text("内置终端")
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::fg),
                    )
                    .child(when(
                        move || term.cwd_label.with(|c| !c.is_empty()),
                        move || {
                            view()
                                .test_id("terminal-cwd")
                                .min_w(px(0.0))
                                .flex_shrink(1.0)
                                .px_2()
                                .py_0p5()
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(ui::border_color)
                                .bg(ui::surface_bg)
                                .child(
                                    text(move || SharedString::from(term.cwd_label.get()))
                                        .text_xs()
                                        .font_family("ui-monospace")
                                        .number_of_lines(1)
                                        .text_color(ui::muted_fg),
                                )
                        },
                    ))
                    .child(when(
                        move || term.title_label.with(Option::is_some),
                        move || {
                            text(move || {
                                SharedString::from(term.title_label.get().unwrap_or_default())
                            })
                            .test_id("terminal-title")
                            .text_xs()
                            .number_of_lines(1)
                            .text_color(ui::fg)
                        },
                    ))
                    .child(when(
                        move || term.shell_label.with(|s| !s.is_empty()),
                        move || {
                            text(move || SharedString::from(term.shell_label.get()))
                                .text_xs()
                                .text_color(ui::muted_fg)
                        },
                    ))
                    .child(
                        view()
                            .test_id("terminal-status")
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .child(ui::controls::status_dot(move || {
                                if running() {
                                    ui::status_online_color()
                                } else {
                                    ui::muted_fg()
                                }
                            }))
                            .child(pill_badge(move || SharedString::from(status.get()), false)),
                    ),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_0p5()
                    .flex_shrink_0()
                    .child(quiet_button_with_tooltip(
                        "terminal-ctrl-c",
                        "Ctrl+C",
                        "中断正在运行的命令",
                        || false,
                        move || !running(),
                        move || term.write_raw(b"\x03"),
                    ))
                    .child(quiet_button(
                        "terminal-clear",
                        "清屏",
                        || false,
                        move || !running(),
                        move || {
                            term.history.with(Vec::clear);
                            if let Some(api) = term.current_api() {
                                api.reset();
                            }
                            term.write_raw(b"\x0c");
                        },
                    ))
                    .child(quiet_button(
                        "terminal-restart",
                        "重启",
                        || false,
                        || false,
                        move || term.spawn(),
                    ))
                    .child(quiet_button_with_tooltip(
                        "terminal-height-toggle",
                        move || SharedString::from(if tall.get() { "标准" } else { "加高" }),
                        "切换终端高度",
                        move || tall.get(),
                        || false,
                        move || tall.update(|t| *t = !*t),
                    ))
                    .child(quiet_button(
                        "terminal-close-btn",
                        "收起",
                        || false,
                        || false,
                        move || term.store.close_terminal(),
                    )),
            )
    }

    fn screen(term: Term, term_ref: ComponentRef<Terminal>) -> impl IntoElement {
        view()
            .flex_1()
            .min_h(px(0.0))
            .p_2()
            .gap_1()
            .child(when(
                move || term.error.with(Option::is_some),
                move || {
                    text(move || {
                        SharedString::from(format!(
                            "终端没有启动：{}。可以点「重启」再试一次。",
                            term.error.get().unwrap_or_default()
                        ))
                    })
                    .test_id("terminal-error")
                    .text_xs()
                    .text_color(ui::status_danger_color)
                },
            ))
            .child(
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .px_3()
                    .py_2()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(ui::border_color)
                    .bg(screen_bg)
                    .overflow_hidden()
                    .child(
                        terminal()
                            .test_id("terminal-screen")
                            .flex_1()
                            .min_h(px(0.0))
                            .scrollback(2000)
                            .font_family("ui-monospace")
                            .font_size(px(12.0))
                            .line_height(px(17.0))
                            .cursor_class("bg-foreground/60")
                            .accessibility_label("内置交互终端")
                            .component_ref(&term_ref)
                            .on_data(move |data: &SharedString| term.write_raw(data.as_bytes()))
                            .on_resize(move |ev: &TerminalEvent| {
                                if let TerminalEvent::Resize(cols, rows) = ev {
                                    term.resize_grid(*rows as u16, *cols as u16);
                                }
                            })
                            .on_title_change(move |t: &SharedString| {
                                let trimmed = t.trim();
                                term.title_label
                                    .set((!trimmed.is_empty()).then(|| trimmed.to_owned()));
                            }),
                    ),
            )
    }

    /// Terminal card surface: warm paper in Light, near-black in Dark.
    fn screen_bg() -> AdaptiveColor {
        AdaptiveColor::rgb(0xFDFCFA, 0x0F0F10)
    }

    /// `/Users/me/dev/x` → `~/dev/x` (only for display).
    fn abbreviate_home(path: &Path) -> String {
        let full = path.display().to_string();
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()));
        if let Some(home) = home {
            let home = Path::new(&home);
            if let Ok(rest) = path.strip_prefix(home) {
                let rest = rest.display().to_string().replace('\\', "/");
                return if rest.is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{rest}")
                };
            }
        }
        full
    }

    fn shell_name(shell: &str) -> String {
        Path::new(shell)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| shell.to_owned())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn shell_and_home_paths_read_short() {
            assert_eq!(shell_name("/bin/zsh"), "zsh");
            if let Some(home) = std::env::var_os("HOME") {
                let p = Path::new(&home).join("dev");
                assert_eq!(abbreviate_home(&p), "~/dev");
                assert_eq!(abbreviate_home(Path::new(&home)), "~");
            }
        }
    }
}
