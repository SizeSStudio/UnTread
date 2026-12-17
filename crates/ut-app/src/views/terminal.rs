//! S3 embedded PTY terminal drawer (`⌘J`, 12 §9.1).
//!
//! The workbench owns the shell. Hiding the drawer stops UI polling without killing a job.
//! The view only re-renders when the PTY's revision moves, so an idle shell costs no redraws.

use nsh_core::prelude::*;

use crate::store::AppStore;
use crate::ui;

/// Drawer heights (`标准` / `加高`).
const HEIGHT_STANDARD: f32 = 240.0;
const HEIGHT_TALL: f32 = 380.0;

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
    use std::path::Path;
    use std::time::Duration;

    use nsh_core::prelude::*;
    use ut_client::terminal::{
        DEFAULT_COLS, DEFAULT_ROWS, TermColor, TerminalRow, TerminalSession, TerminalSnapshot,
        TerminalSpan,
    };

    use crate::store::AppStore;
    use crate::ui::{
        self,
        controls::{ime_input_field, pill_badge, quiet_button, quiet_button_with_tooltip},
        icons::{Icon, icon},
    };

    /// How often the drawer checks the PTY revision counter.
    const POLL_PERIOD: Duration = Duration::from_millis(60);
    /// Every this many idle ticks (~1 s) take a snapshot anyway, so a shell that exits after its
    /// last output still flips the status pill.
    const IDLE_RESYNC_TICKS: u32 = 16;
    /// Monospace metrics used to fit the PTY grid to the viewport (12 pt `ui-monospace`).
    const CHAR_WIDTH: f32 = 7.25;
    const LINE_HEIGHT: f32 = 17.0;
    const SCREEN_PAD_X: f32 = 12.0;
    const SCREEN_PAD_Y: f32 = 8.0;

    /// Terminal state owned by the workbench.
    #[derive(Clone, Copy)]
    pub(super) struct Term {
        draft: Signal<String>,
        store: AppStore,
        /// Dropping the session kills and reaps its shell (`TerminalSession: Drop`).
        session: Stored<Option<TerminalSession>>,
        snapshot: Signal<Option<TerminalSnapshot>>,
        error: Signal<Option<String>>,
        last_rev: Stored<u64>,
        ticks: Stored<u32>,
        /// Current PTY grid (rows, cols), fitted to the viewport on layout.
        dims: Stored<(u16, u16)>,
    }

    impl Term {
        pub(super) fn new(store: AppStore) -> Self {
            let session = stored(None);
            cleanup(move || {
                session.try_with(Option::take);
            });
            Self {
                draft: signal(String::new()),
                store,
                session,
                snapshot: signal(None),
                error: signal(None),
                last_rev: stored(0),
                ticks: stored(0),
                dims: stored((DEFAULT_ROWS, DEFAULT_COLS)),
            }
        }

        /// (Re)spawns the login shell in the active project's directory.
        fn spawn(self) {
            // Reap the previous shell before starting the next one.
            drop(self.session.replace(None));
            self.last_rev.replace(0);
            self.snapshot.set(None);
            let cwd = self.store.active_terminal_cwd();
            let (rows, cols) = self.dims.get();
            match TerminalSession::spawn_shell(cwd.as_deref(), rows, cols) {
                Ok(session) => {
                    self.snapshot.set(Some(session.snapshot()));
                    self.last_rev.replace(session.revision());
                    self.session.replace(Some(session));
                    self.error.set(None);
                }
                Err(err) => self.error.set(Some(err)),
            }
        }

        /// Pulls a fresh snapshot only when the PTY revision moved (or on the idle resync tick).
        fn poll(self) {
            let last_rev = self.last_rev;
            let ticks = self.ticks;
            let next = self.session.with(|slot| {
                let session = slot.as_ref()?;
                let rev = session.revision();
                let tick = ticks.with(|t| {
                    *t = t.wrapping_add(1);
                    *t
                });
                if rev == last_rev.get() && !tick.is_multiple_of(IDLE_RESYNC_TICKS) {
                    return None;
                }
                last_rev.replace(rev);
                Some(session.snapshot())
            });
            if let Some(snap) = next
                && self
                    .snapshot
                    .with_untracked(|cur| cur.as_ref() != Some(&snap))
            {
                self.snapshot.set(Some(snap));
            }
        }

        fn with_session(self, f: impl FnOnce(&TerminalSession)) {
            self.session.with(|slot| {
                if let Some(session) = slot.as_ref() {
                    f(session);
                }
            });
        }

        fn write_line(self, line: &str) {
            let mut failed = None;
            self.with_session(|s| {
                if let Err(err) = s.write_bytes(format!("{line}\r").as_bytes()) {
                    failed = Some(err);
                }
            });
            if let Some(err) = failed {
                self.error.set(Some(err));
            }
        }

        /// Fits the PTY grid to the viewport so rows never wrap.
        fn fit(self, width: f32, height: f32) {
            let cols = ((width - SCREEN_PAD_X * 2.0) / CHAR_WIDTH)
                .floor()
                .clamp(20.0, 400.0) as u16;
            let rows = ((height - SCREEN_PAD_Y * 2.0) / LINE_HEIGHT)
                .floor()
                .clamp(4.0, 200.0) as u16;
            if self.dims.get() == (rows, cols) {
                return;
            }
            self.dims.replace((rows, cols));
            self.with_session(|s| {
                let _ = s.resize(rows, cols);
            });
        }

        fn scroll_by(self, delta: isize) {
            let (offset, max) = self.snapshot.with_untracked(|s| {
                s.as_ref()
                    .map_or((0, 0), |s| (s.scroll_offset, s.scrollback_len))
            });
            let next = offset.saturating_add_signed(delta).min(max.max(offset));
            self.with_session(|s| s.set_scrollback(next));
            self.poll();
        }

        fn running(self) -> bool {
            self.snapshot
                .with(|s| s.as_ref().is_some_and(|s| s.exited.is_none()))
        }
    }

    pub(super) fn drawer_body(term: Term, tall: Signal<bool>) -> AnyElement {
        if term.session.with(|s| s.is_none()) {
            term.spawn();
        } else {
            term.poll();
        }
        set_interval(POLL_PERIOD, move || term.poll());

        view()
            .flex_1()
            .min_h(px(0.0))
            .child(header(term, tall))
            .child(screen(term))
            .child(input_row(term))
            .into_element()
    }

    fn header(term: Term, tall: Signal<bool>) -> impl IntoElement {
        let cwd = computed(move || {
            term.snapshot
                .with(|s| s.as_ref().map(|s| abbreviate_home(&s.cwd)))
                .unwrap_or_default()
        });
        let shell = computed(move || {
            term.snapshot
                .with(|s| s.as_ref().map(|s| shell_name(&s.shell)))
                .unwrap_or_default()
        });
        let status = computed(move || {
            term.snapshot.with(|s| match s.as_ref().map(|s| s.exited) {
                None if term.error.with(Option::is_some) => "未启动".to_owned(),
                None => "启动中".to_owned(),
                Some(None) => "运行中".to_owned(),
                Some(Some(0)) => "已结束".to_owned(),
                Some(Some(code)) => format!("已结束 · {code}"),
            })
        });
        let scrolled = computed(move || {
            term.snapshot
                .with(|s| s.as_ref().is_some_and(|s| s.scroll_offset > 0))
        });
        let has_history = computed(move || {
            term.snapshot
                .with(|s| s.as_ref().is_some_and(|s| s.scrollback_len > 0))
        });
        let running = move || term.running();

        view()
            .test_id("terminal-header")
            .flex_row()
            .items_center()
            .justify_between()
            .gap_3()
            .h(px(40.0))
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
                        move || cwd.with(|c| !c.is_empty()),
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
                                    text(move || SharedString::from(cwd.get()))
                                        .text_xs()
                                        .font_family("ui-monospace")
                                        .number_of_lines(1)
                                        .text_color(ui::muted_fg),
                                )
                        },
                    ))
                    .child(when(
                        move || shell.with(|s| !s.is_empty()),
                        move || {
                            text(move || SharedString::from(shell.get()))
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
                                if term.running() {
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
                    .child(when(
                        move || has_history.get(),
                        move || {
                            view()
                                .flex_row()
                                .items_center()
                                .gap_0p5()
                                .child(quiet_button_with_tooltip(
                                    "terminal-scroll-up",
                                    "↑",
                                    "查看更早的输出",
                                    || false,
                                    || false,
                                    move || {
                                        let page = term.dims.get().0.max(2) as isize / 2;
                                        term.scroll_by(page);
                                    },
                                ))
                                .child(quiet_button_with_tooltip(
                                    "terminal-scroll-down",
                                    "↓",
                                    "查看更新的输出",
                                    || false,
                                    move || !scrolled.get(),
                                    move || {
                                        let page = term.dims.get().0.max(2) as isize / 2;
                                        term.scroll_by(-page);
                                    },
                                ))
                                .child(when(
                                    move || scrolled.get(),
                                    move || {
                                        quiet_button(
                                            "terminal-scroll-bottom",
                                            "回到最新",
                                            || false,
                                            || false,
                                            move || {
                                                term.with_session(|s| s.set_scrollback(0));
                                                term.poll();
                                            },
                                        )
                                    },
                                ))
                        },
                    ))
                    .child(quiet_button_with_tooltip(
                        "terminal-ctrl-c",
                        "Ctrl+C",
                        "中断正在运行的命令",
                        || false,
                        move || !running(),
                        move || {
                            term.with_session(|s| {
                                let _ = s.write_bytes(b"\x03");
                            });
                        },
                    ))
                    .child(quiet_button(
                        "terminal-clear",
                        "清屏",
                        || false,
                        move || !running(),
                        move || term.with_session(TerminalSession::clear),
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

    fn screen(term: Term) -> impl IntoElement {
        view().flex_1().min_h(px(0.0)).p_2().child(
            scroll()
                .test_id("terminal-screen")
                .flex_1()
                .rounded(px(8.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(screen_bg)
                .on_layout(move |b: &Bounds<Points>| {
                    term.fit(b.size.width.0, b.size.height.0);
                })
                .child(
                    view()
                        .px(px(SCREEN_PAD_X))
                        .py(px(SCREEN_PAD_Y))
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
                        // Rebuilt only when the snapshot signal changes (revision moved).
                        .child(dynamic(move || {
                            term.snapshot.with(|snap| match snap {
                                Some(snap) => render_rows(snap),
                                None => view().into_element(),
                            })
                        })),
                ),
        )
    }

    fn input_row(term: Term) -> impl IntoElement {
        let draft = term.draft;
        let submit = move |line: String| {
            term.write_line(&line);
            draft.set(String::new());
        };
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .pb_2()
            .child(
                text("›")
                    .text_sm()
                    .font_family("ui-monospace")
                    .text_color(ui::muted_fg),
            )
            .child(ime_input_field(
                "terminal-input",
                "输入命令后按 Enter 执行…",
                move || !term.running(),
                move || draft.get(),
                move |v| draft.set(v.to_owned()),
                move |v| submit(v.to_owned()),
            ))
            .child(ui::controls::action_button(
                "terminal-send-btn",
                "执行",
                false,
                move || !term.running(),
                move || submit(draft.get_untracked()),
            ))
    }

    fn render_rows(snap: &TerminalSnapshot) -> AnyElement {
        let show_cursor = snap.cursor_visible && snap.scroll_offset == 0;
        let (cursor_row, cursor_col) = snap.cursor;
        let mut lines = view().gap_0();
        for (idx, row) in snap.rows.iter().enumerate() {
            let cursor = (show_cursor && idx == usize::from(cursor_row)).then_some(cursor_col);
            lines = lines.child(render_row(row, cursor));
        }
        lines.into_element()
    }

    fn render_row(row: &TerminalRow, cursor: Option<u16>) -> AnyElement {
        let spans = match cursor {
            Some(col) => with_cursor(&row.spans, usize::from(col)),
            None => row.spans.clone(),
        };
        let mut line = text("")
            .text_xs()
            .font_family("ui-monospace")
            .line_height(px(LINE_HEIGHT))
            .number_of_lines(1)
            .text_color(ui::fg);
        if spans.is_empty() {
            // Keep blank rows one line tall.
            return line.child(text(" ")).into_element();
        }
        for span in spans {
            line = line.child(render_span(&span));
        }
        line.into_element()
    }

    fn render_span(span: &TerminalSpan) -> impl IntoElement + use<> {
        let (fg, bg) = if span.inverse {
            (
                if span.bg == TermColor::Default {
                    screen_bg()
                } else {
                    ansi_color(span.bg)
                },
                Some(if span.fg == TermColor::Default {
                    ui::fg()
                } else {
                    ansi_color(span.fg)
                }),
            )
        } else {
            let fg = if span.fg == TermColor::Default {
                ui::fg()
            } else {
                ansi_color(span.fg)
            };
            let bg = (span.bg != TermColor::Default).then(|| ansi_color(span.bg));
            (fg, bg)
        };
        let fg = if span.dim { fg.opacity(0.6) } else { fg };
        let mut el = text(SharedString::from(span.text.clone())).text_color(fg);
        if let Some(bg) = bg {
            el = el.bg(bg);
        }
        if span.bold {
            el = el.font_weight(FontWeight::SEMIBOLD);
        }
        if span.underline {
            el = el.underline();
        }
        el
    }

    /// Approximates terminal display column width (2 for East Asian Wide / Fullwidth / Emoji,
    /// 0 for combining diacritics / joiners, 1 otherwise) to align `vt100` cursor grid columns.
    fn char_display_width(ch: char) -> usize {
        let u = ch as u32;
        if ch.is_control()
            || matches!(
                u,
                0x0300..=0x036F
                    | 0x1AB0..=0x1AFF
                    | 0x1DC0..=0x1DFF
                    | 0x200B..=0x200F
                    | 0x20D0..=0x20FF
                    | 0xFE00..=0xFE0F
                    | 0xFE20..=0xFE2F
            )
        {
            return 0;
        }
        if matches!(
            u,
            0x1100..=0x115F
                | 0x2329..=0x232A
                | 0x2E80..=0x303E
                | 0x3040..=0x33FF
                | 0x3400..=0x4DBF
                | 0x4E00..=0xA4CF
                | 0xA960..=0xA97F
                | 0xAC00..=0xD7A3
                | 0xF900..=0xFAFF
                | 0xFE10..=0xFE19
                | 0xFE30..=0xFE6F
                | 0xFF00..=0xFF60
                | 0xFFE0..=0xFFE6
                | 0x1F300..=0x1FAFF
                | 0x20000..=0x3FFFD
        ) {
            return 2;
        }
        1
    }

    /// Splits `spans` into display-column cells and marks grid column `col` as the (inverse)
    /// cursor cell, padding only the missing columns past the row's trimmed display width.
    fn with_cursor(spans: &[TerminalSpan], col: usize) -> Vec<TerminalSpan> {
        let mut cells: Vec<(TerminalSpan, usize)> = Vec::new();
        let mut width: usize = 0;
        for span in spans {
            for ch in span.text.chars() {
                let w = char_display_width(ch);
                cells.push((
                    TerminalSpan {
                        text: ch.to_string(),
                        ..span.clone()
                    },
                    w,
                ));
                width += w;
            }
        }
        while width <= col {
            cells.push((
                TerminalSpan {
                    text: " ".to_owned(),
                    fg: TermColor::Default,
                    bg: TermColor::Default,
                    bold: false,
                    dim: false,
                    underline: false,
                    inverse: false,
                },
                1,
            ));
            width += 1;
        }
        let mut cursor_x = 0;
        for (cell, w) in &mut cells {
            let cell_w = (*w).max(1);
            if col >= cursor_x && col < cursor_x + cell_w {
                cell.inverse = !cell.inverse;
                break;
            }
            cursor_x += *w;
        }
        // Merge identically styled neighbours back into runs.
        let mut out: Vec<TerminalSpan> = Vec::new();
        for (cell, _) in cells {
            if let Some(last) = out.last_mut()
                && same_style(last, &cell)
            {
                last.text.push_str(&cell.text);
            } else {
                out.push(cell);
            }
        }
        out
    }

    fn same_style(a: &TerminalSpan, b: &TerminalSpan) -> bool {
        a.fg == b.fg
            && a.bg == b.bg
            && a.bold == b.bold
            && a.dim == b.dim
            && a.underline == b.underline
            && a.inverse == b.inverse
    }

    /// Terminal card surface: warm paper in Light, near-black in Dark (ink stays high-contrast).
    fn screen_bg() -> AdaptiveColor {
        AdaptiveColor::rgb(0xFDFCFA, 0x0F0F10)
    }

    /// The 16 base ANSI colours, each tuned per appearance so they stay legible on `screen_bg`.
    const BASE16: [(u32, u32); 16] = [
        (0x18181B, 0x3F3F46), // black
        (0xB42318, 0xF87171), // red
        (0x15803D, 0x4ADE80), // green
        (0xA16207, 0xFACC15), // yellow
        (0x1D4ED8, 0x60A5FA), // blue
        (0x7E22CE, 0xC084FC), // magenta
        (0x0E7490, 0x22D3EE), // cyan
        (0x52525B, 0xD4D4D8), // white
        (0x71717A, 0x71717A), // bright black
        (0xDC2626, 0xFCA5A5), // bright red
        (0x16A34A, 0x86EFAC), // bright green
        (0xCA8A04, 0xFDE68A), // bright yellow
        (0x2563EB, 0x93C5FD), // bright blue
        (0x9333EA, 0xD8B4FE), // bright magenta
        (0x0891B2, 0x67E8F9), // bright cyan
        (0x27272A, 0xFAFAFA), // bright white
    ];

    fn ansi_color(c: TermColor) -> AdaptiveColor {
        match c {
            TermColor::Default => ui::fg(),
            TermColor::Indexed(i) => {
                if let Some(&(light, dark)) = BASE16.get(usize::from(i)) {
                    AdaptiveColor::rgb(light, dark)
                } else {
                    let rgb = xterm256(i);
                    AdaptiveColor::rgb(rgb, rgb)
                }
            }
            TermColor::Rgb(r, g, b) => {
                let rgb = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
                AdaptiveColor::rgb(rgb, rgb)
            }
        }
    }

    /// xterm-256 colour cube (16–231) and grey ramp (232–255) as `0xRRGGBB`.
    fn xterm256(i: u8) -> u32 {
        if i >= 232 {
            let v = 8 + 10 * u32::from(i - 232);
            return (v << 16) | (v << 8) | v;
        }
        let n = u32::from(i.saturating_sub(16));
        let level = |x: u32| if x == 0 { 0 } else { 55 + 40 * x };
        let (r, g, b) = (level(n / 36), level((n / 6) % 6), level(n % 6));
        (r << 16) | (g << 8) | b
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
        fn xterm_palette_maps_cube_and_grey_ramp() {
            assert_eq!(xterm256(16), 0x000000);
            assert_eq!(xterm256(231), 0xFFFFFF);
            assert_eq!(xterm256(196), 0xFF0000);
            assert_eq!(xterm256(232), 0x080808);
            assert_eq!(xterm256(255), 0xEEEEEE);
        }

        #[test]
        fn cursor_cell_is_inverted_and_padded_past_trimmed_end() {
            let span = TerminalSpan {
                text: "ab".to_owned(),
                fg: TermColor::Default,
                bg: TermColor::Default,
                bold: false,
                dim: false,
                underline: false,
                inverse: false,
            };
            let out = with_cursor(std::slice::from_ref(&span), 1);
            assert_eq!(out.len(), 2);
            assert_eq!(out[0].text, "a");
            assert!(out[1].inverse && out[1].text == "b");

            let out = with_cursor(std::slice::from_ref(&span), 4);
            let joined: String = out.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(joined, "ab   ");
            assert!(out.last().is_some_and(|s| s.inverse && s.text == " "));
        }

        #[test]
        fn cursor_cell_tracks_wide_cjk_display_columns() {
            let span = TerminalSpan {
                text: "港口 $ ".to_owned(),
                fg: TermColor::Default,
                bg: TermColor::Default,
                bold: false,
                dim: false,
                underline: false,
                inverse: false,
            };
            // "港"(2) + "口"(2) + " "(1) + "$"(1) + " "(1) = 7 display columns; cursor at col 7
            // sits immediately after the trailing space without extra padding.
            let out = with_cursor(&[span], 7);
            assert_eq!(out.len(), 2);
            assert_eq!(out[0].text, "港口 $ ");
            assert!(!out[0].inverse);
            assert_eq!(out[1].text, " ");
            assert!(out[1].inverse);
        }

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
