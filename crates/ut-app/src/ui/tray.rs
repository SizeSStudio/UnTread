//! Desktop menu bar tray wrapper over `nsh_core::element::desktop::set_tray` (12 §5.1, §8).
//!
//! Follows `examples/tray`: shows the template icon + live `"等你 N"` counter in the macOS
//! menu bar, hides the main window on close so the app stays resident, and restores or quits
//! from the tray menu.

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
pub fn install_tray(waiting_count: impl Fn() -> usize + Copy + 'static) {
    let win = current_window();
    let win_state = win.clone();
    let shown = computed(move || win_state.state().is_some_and(|s| s.visible));

    effect(move || {
        let count = waiting_count();
        let is_visible = shown.get();
        let label = format!("等你 {count}");
        let toggle_label = if is_visible {
            "隐藏 UnTread"
        } else {
            "显示 UnTread"
        };
        let win_click = win.clone();
        let win_menu = win.clone();

        set_tray(
            tray()
                .icon(ImageSrc::svg_markup(TRAY_SVG))
                .tooltip(format!("UnTread · {label}"))
                .title([TrayTitleRun::new(format!(" {label}"))])
                .on_click(move |_| win_click.focus())
                .menu([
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
