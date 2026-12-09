//! Root desktop workbench shell assembling the sidebar rail and routed workspace panel (12 §5.1).

use nsh_core::prelude::*;
use ut_client::app_state::{DesktopRoute, format_seat_badge};
use ut_protocol::api::views::WaitingView;

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{empty_state, pill_badge},
    dock::{PANEL_MAIN, PANEL_SIDEBAR, initial_workbench_layout, workspace_dock},
    probe::{attach_probe_hooks, note_first_layout},
    tray::install_tray,
};
use crate::views::{
    main_chat::main_chat_view, project::project_workbench_view, sidebar::sidebar_view,
};

fn waiting_overview(store: AppStore) -> impl IntoElement {
    let items = computed(move || {
        store.read(|app| {
            app.session
                .store
                .waiting_sorted()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    scroll().flex_1().child(
        view()
            .p_5()
            .gap_3()
            .child(
                text(move || {
                    SharedString::from(format!("等你 {}", store.read(|app| app.waiting_count())))
                })
                .test_id("route-title")
                .text_xl()
                .font_weight(FontWeight::BOLD)
                .text_color(ui::fg),
            )
            .child(when(
                move || items.with(|list| list.is_empty()),
                || empty_state("目前没有需要你处理的事项"),
            ))
            .child(each(
                items,
                |w: &WaitingView| w.id.clone(),
                |w, _| {
                    view()
                        .p_4()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::card_bg)
                        .child(
                            text(move || w.with(|x| SharedString::from(x.title.clone())))
                                .text_base()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::fg),
                        )
                },
            )),
    )
}

fn seat_overview(store: AppStore) -> impl IntoElement {
    view()
        .flex_1()
        .p_5()
        .gap_3()
        .child(
            text("席位状态")
                .test_id("route-title")
                .text_xl()
                .font_weight(FontWeight::BOLD)
                .text_color(ui::fg),
        )
        .child(
            view()
                .p_4()
                .gap_2()
                .rounded(ui::radius)
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(pill_badge(
                    move || {
                        store.read(|app| {
                            SharedString::from(format_seat_badge(app.session.store.seat.as_ref()))
                        })
                    },
                    true,
                )),
        )
}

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
            move || waiting_overview(store),
        ))
        .child(when(
            move || matches!(route.get(), DesktopRoute::Seat),
            move || seat_overview(store),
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
