//! Desktop menu bar tray wrapper over `nsh_core::element::desktop::set_tray` (12 §5.1, §8).
//!
//! Displays the template icon + live `"等你 N"` badge, current seat summary, quick jumps to
//! `主对话` and `等你`, show/hide window toggle, and Quit.

use nsh_core::{
    desktop::{MenuRole, TrayTitleRun},
    element::{
        ImageSrc,
        desktop::{MenuItem, current_window, set_tray, tray},
    },
    prelude::*,
};

/// Embedded monochrome template SVG markup for the macOS/Linux/Windows system tray.
const TRAY_SVG: &str = include_str!("../../assets/tray.svg");

/// Installs reactive tray state and cleanup on the current window owner.
pub fn install_tray(
    waiting_count: impl Fn() -> usize + Copy + 'static,
    seat_summary: impl Fn() -> String + Copy + 'static,
    on_open_waiting: impl Fn() + Copy + 'static,
    on_open_main_chat: impl Fn() + Copy + 'static,
) {
    let win = current_window();
    let win_state = win.clone();
    let shown = computed(move || win_state.state().is_some_and(|s| s.visible));

    effect(move || {
        let count = waiting_count();
        let seat = seat_summary();
        let is_visible = shown.get();
        let label = format!("等你 {count}");
        let toggle_label = if is_visible {
            "隐藏 UnTread"
        } else {
            "显示 UnTread"
        };
        let win_click = win.clone();
        let win_wait = win.clone();
        let win_chat = win.clone();
        let win_menu = win.clone();

        set_tray(
            tray()
                .icon(ImageSrc::svg_markup(TRAY_SVG))
                .tooltip(format!("UnTread · {label} · {seat}"))
                .title([TrayTitleRun::new(format!(" {label}"))])
                .on_click(move |_| win_click.focus())
                .menu([
                    MenuItem::new(format!("打开{label}")).on_select(move || {
                        on_open_waiting();
                        win_wait.focus();
                    }),
                    MenuItem::new("打开主对话").on_select(move || {
                        on_open_main_chat();
                        win_chat.focus();
                    }),
                    MenuItem::separator(),
                    MenuItem::new(format!("席位：{seat}")).disabled(true),
                    MenuItem::separator(),
                    MenuItem::new(toggle_label).on_select(move || {
                        if is_visible {
                            win_menu.hide();
                        } else {
                            win_menu.focus();
                        }
                    }),
                    MenuItem::separator(),
                    MenuItem::role(MenuRole::Quit),
                ]),
        );
    });

    cleanup(|| set_tray(None));
}
