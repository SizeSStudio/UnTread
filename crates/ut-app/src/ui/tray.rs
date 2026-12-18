//! Desktop menu bar tray wrapper over `nsh_core::element::desktop::set_tray` (12 §5.1, §8).
//!
//! Displays the monochrome template icon + quiet waiting count badge (omitted at 0), current seat
//! summary, quick jumps to `等你`, `主对话`, and `设置…`, show/hide window toggle, and Quit.
//! On macOS clicking the menu bar icon opens the dropdown menu natively; on Windows/Linux a
//! primary click restores the window and secondary click opens the menu.

use nsh_core::{
    desktop::{MenuRole, TrayTitleRun},
    element::{
        ImageSrc,
        desktop::{MenuItem, current_window, set_tray, tray},
    },
    platform::Os,
    prelude::*,
};

/// Embedded monochrome template SVG markup for the macOS/Linux/Windows system tray.
const TRAY_SVG: &str = include_str!("../../assets/tray.svg");

/// Installs reactive tray state and cleanup on the current window owner.
#[allow(clippy::too_many_arguments)]
pub fn install_tray(
    waiting_count: impl Fn() -> usize + Copy + 'static,
    seat_summary: impl Fn() -> String + Copy + 'static,
    update_action_label: impl Fn() -> Option<String> + Copy + 'static,
    on_open_waiting: impl Fn() + Copy + 'static,
    on_open_main_chat: impl Fn() + Copy + 'static,
    on_open_settings: impl Fn() + Copy + 'static,
    on_trigger_update: impl Fn() + Copy + 'static,
) {
    let win = current_window();
    let win_state = win.clone();
    let shown = computed(move || win_state.state().is_some_and(|s| s.visible));
    let is_macos = os() == Os::MacOs;

    effect(move || {
        let count = waiting_count();
        let seat = seat_summary();
        let update_label = update_action_label();
        let is_visible = shown.get();
        let waiting_label = if count > 0 {
            format!("等你 {count}")
        } else {
            "今日".to_owned()
        };
        let tooltip = if count > 0 {
            format!("UnTread · 等你 {count} · {seat}")
        } else {
            format!("UnTread · {seat}")
        };
        let toggle_label = if is_visible {
            "隐藏 UnTread"
        } else {
            "显示 UnTread"
        };
        let win_click = win.clone();
        let win_wait = win.clone();
        let win_chat = win.clone();
        let win_settings = win.clone();
        let win_update = win.clone();
        let win_menu = win.clone();

        let mut menu = vec![
            MenuItem::new(format!("打开{waiting_label}")).on_select(move || {
                on_open_waiting();
                win_wait.show();
                win_wait.focus();
            }),
            MenuItem::new("打开主对话").on_select(move || {
                on_open_main_chat();
                win_chat.show();
                win_chat.focus();
            }),
            MenuItem::separator(),
        ];
        if let Some(label) = update_label {
            menu.push(MenuItem::new(label).on_select(move || {
                on_trigger_update();
                win_update.show();
                win_update.focus();
            }));
        }
        menu.extend([
            MenuItem::new("设置…").on_select(move || {
                on_open_settings();
                win_settings.show();
                win_settings.focus();
            }),
            MenuItem::new(format!("席位：{seat}")).disabled(true),
            MenuItem::separator(),
            MenuItem::new(toggle_label).on_select(move || {
                if is_visible {
                    win_menu.hide();
                } else {
                    win_menu.show();
                    win_menu.focus();
                }
            }),
            MenuItem::separator(),
            MenuItem::role(MenuRole::Quit).label("退出 UnTread"),
        ]);

        let mut item = tray()
            .icon(ImageSrc::svg_markup(TRAY_SVG))
            .tooltip(tooltip)
            .menu(menu);
        // Quiet menu bar: only draw a title next to the icon when items wait on the user.
        if count > 0 {
            item = item.title([TrayTitleRun::new(format!(" 等你 {count}"))]);
        }
        // On macOS left-clicking the status icon opens the menu natively; Windows/Linux focus the window.
        if !is_macos {
            item = item.on_click(move |_| {
                win_click.show();
                win_click.focus();
            });
        }
        set_tray(item);
    });

    cleanup(|| set_tray(None));
}
