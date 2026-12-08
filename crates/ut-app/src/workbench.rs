//! Root desktop workbench shell assembling the sidebar rail and routed workspace panel (12 §5.1).

use nsh_core::prelude::*;
use ut_client::app_state::DesktopRoute;

use crate::store::AppStore;
use crate::ui::{
    self,
    dock::{PANEL_MAIN, PANEL_SIDEBAR, initial_workbench_layout, workspace_dock},
    probe::{attach_probe_hooks, note_first_layout},
    tray::install_tray,
};
use crate::views::{
    main_chat::main_chat_view, project::project_workbench_view, seat::seat_view,
    sidebar::sidebar_view, waiting::waiting_view,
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
            move || matches!(route.get(), DesktopRoute::Project { .. }),
            move || project_workbench_view(store),
        ))
        .into_element()
}

/// Root workbench view mounted inside the desktop window.
pub(crate) fn workbench(show_demo_controls: bool) -> impl IntoElement {
    let store = AppStore::new_demo(show_demo_controls);
    let dock_layout = signal(initial_workbench_layout());

    install_tray(move || store.read(|app| app.waiting_count()));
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
