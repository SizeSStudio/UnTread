//! Left navigation rail: global routes (`主对话`, `等你 N`, `席位`) and workspace projects.

use nsh_core::prelude::*;
use ut_client::app_state::{DesktopRoute, ProjectTab, format_patrol_status, format_seat_badge};
use ut_protocol::api::views::ProjectView;

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{action_button, pill_badge, section_label, sidebar_row},
};

/// Renders the left navigation sidebar inside the dock rail.
pub(crate) fn sidebar_view(store: AppStore) -> AnyElement {
    let projects = computed(move || {
        store.read(|app| {
            app.session
                .store
                .projects_sorted()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    view()
        .flex_1()
        .bg(ui::card_bg)
        .p_3()
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text("UnTread")
                                .text_lg()
                                .font_weight(FontWeight::BOLD)
                                .text_color(ui::fg),
                        )
                        .child(when(
                            move || store.read(|app| app.is_demo_mode),
                            || pill_badge("演示模式", false),
                        )),
                )
                .child(pill_badge(
                    move || format!("等你 {}", store.read(|app| app.waiting_count())),
                    true,
                )),
        )
        .child(
            view()
                .gap_1()
                .child(section_label("全局"))
                .child(sidebar_row(
                    "nav-main-chat",
                    "主对话",
                    move || {
                        store.read(|app| {
                            SharedString::from(format_seat_badge(app.session.store.seat.as_ref()))
                        })
                    },
                    move || store.read(|app| matches!(app.route, DesktopRoute::MainChat)),
                    move || store.open_main_chat(),
                ))
                .child(sidebar_row(
                    "nav-waiting",
                    move || {
                        SharedString::from(format!(
                            "等你 {}",
                            store.read(|app| app.waiting_count())
                        ))
                    },
                    "审批 · 发件箱 · 询问 · 复核",
                    move || store.read(|app| matches!(app.route, DesktopRoute::Waiting)),
                    move || store.open_waiting(),
                ))
                .child(sidebar_row(
                    "nav-seat",
                    "席位状态",
                    move || {
                        store.read(|app| {
                            SharedString::from(format_seat_badge(app.session.store.seat.as_ref()))
                        })
                    },
                    move || store.read(|app| matches!(app.route, DesktopRoute::Seat)),
                    move || store.open_seat(),
                ))
                .child(sidebar_row(
                    "nav-pairing",
                    "配对与连接",
                    move || SharedString::from(store.read(|app| app.connection_status_label())),
                    move || store.read(|app| matches!(app.route, DesktopRoute::Pairing)),
                    move || store.open_pairing(),
                )),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(section_label("项目"))
                .child(action_button(
                    "add-project-btn",
                    "+ 添加",
                    false,
                    || false,
                    move || store.pick_and_add_project(),
                )),
        )
        .child(scroll().flex_1().child(view().gap_1().child(each(
            projects,
            |p: &ProjectView| p.id.0.clone(),
            move |proj, _| {
                let id = proj.get_untracked().id;
                let id_sel = id.clone();
                let id_press = id.clone();
                let test_id = format!("project-{}", id.0);
                sidebar_row(
                    &test_id,
                    move || proj.with(|p| SharedString::from(p.name.clone())),
                    move || {
                        proj.with(|p| {
                            let patrol = format_patrol_status(p.patrol.status);
                            if p.outbox_pending > 0 {
                                SharedString::from(format!(
                                    "巡检{patrol} · 发件箱 {}",
                                    p.outbox_pending
                                ))
                            } else {
                                SharedString::from(format!("巡检{patrol}"))
                            }
                        })
                    },
                    move || {
                        store.read(|app| {
                            matches!(
                                &app.route,
                                DesktopRoute::Project { project_id, .. } if project_id == &id_sel
                            )
                        })
                    },
                    move || store.open_project(id_press.clone(), ProjectTab::Threads),
                )
            },
        ))))
        .into_element()
}
