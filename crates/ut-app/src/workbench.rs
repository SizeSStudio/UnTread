//! Root desktop workbench shell assembling the sidebar rail and routed workspace panel (12 §5.1).

use nsh_core::{element::desktop::current_window, prelude::*};
use ut_client::app_state::{DesktopRoute, format_seat_badge};

use crate::store::AppStore;
use crate::ui::{
    self,
    dock::{PANEL_MAIN, PANEL_SIDEBAR, initial_workbench_layout, workspace_dock},
    probe::{attach_probe_hooks, note_first_layout},
    tray::install_tray,
};
use crate::views::{
    main_chat::main_chat_view, pairing::pairing_view, project::project_workbench_view,
    seat::seat_view, sidebar::sidebar_view, waiting::waiting_view,
};

fn main_panel(store: AppStore) -> AnyElement {
    let route = computed(move || store.read(|app| app.route.clone()));

    view()
        .flex_1()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .child(when(
            move || matches!(route.get(), DesktopRoute::MainChat),
            move || main_chat_view(store),
        ))
        .child(when(
            move || matches!(route.get(), DesktopRoute::Waiting),
            move || waiting_view(store),
        ))
        .child(when(
            move || matches!(route.get(), DesktopRoute::Seat),
            move || seat_view(store),
        ))
        .child(when(
            move || matches!(route.get(), DesktopRoute::Pairing),
            move || pairing_view(store),
        ))
        .child(when(
            move || matches!(route.get(), DesktopRoute::Project { .. }),
            move || project_workbench_view(store),
        ))
        .into_element()
}

/// How often the UI drains the hub link.
const EVENT_PUMP_PERIOD: std::time::Duration = std::time::Duration::from_millis(50);

/// Root workbench view mounted inside the desktop window.
pub(crate) fn workbench(show_demo_controls: bool) -> impl IntoElement {
    let store = AppStore::new_demo(show_demo_controls);
    let dock_layout = signal(initial_workbench_layout());
    // The event pump (#356): inbound frames and write receipts, plus drops and redials on a live link.
    // Each run only drains channels, so it never blocks the UI thread. nsh tasks are detached: this
    // runs until the workbench (its owner) goes away.
    set_interval(EVENT_PUMP_PERIOD, move || store.poll_events());

    install_tray(
        move || store.read(|app| app.waiting_count()),
        move || store.read(|app| format_seat_badge(app.session.store.seat.as_ref())),
        move || store.open_waiting(),
        move || store.open_main_chat(),
    );
    let hotkey_win = current_window();
    let mut last_hotkey_gen = crate::current_hotkey_focus_gen();
    spawn(async move {
        loop {
            last_hotkey_gen = crate::wait_for_hotkey_focus(last_hotkey_gen).await;
            hotkey_win.show();
            hotkey_win.focus();
        }
    });
    attach_probe_hooks();

    view()
        .flex_1()
        .bg(ui::surface_bg)
        .text_color(ui::fg)
        .on_layout(|_: &Bounds<Points>| note_first_layout())
        .child(workspace_dock(
            dock_layout,
            move |panel_id| match panel_id {
                PANEL_SIDEBAR => sidebar_view(store),
                PANEL_MAIN => main_panel(store),
                _ => view().flex_1().into_element(),
            },
        ))
}
