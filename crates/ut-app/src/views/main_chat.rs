//! Global `主对话` route (`console:main`, Direction A v8 quiet editorial layout).

use nsh_core::prelude::*;
use ut_client::app_state::format_seat_badge;

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{pill_badge, quiet_button},
};
use crate::views::thread::lane_conversation_view;

/// Global `主对话` route (`console:main`).
pub(crate) fn main_chat_view(store: AppStore) -> impl IntoElement {
    view()
        .flex_1()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px_5()
                .py_3()
                .border_b_1()
                .border_color(ui::border_color)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2p5()
                        .child(
                            text("主对话")
                                .test_id("route-title")
                                .text_lg()
                                .font_weight(FontWeight::BOLD)
                                .text_color(ui::fg),
                        )
                        .child(
                            text("与飞书私聊同步 · 跨项目对话")
                                .text_xs()
                                .text_color(ui::muted_fg),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(pill_badge(
                            move || {
                                store.read(|app| {
                                    SharedString::from(format_seat_badge(
                                        app.session.store.seat.as_ref(),
                                    ))
                                })
                            },
                            false,
                        ))
                        .child(quiet_button(
                            "main-chat-progress-btn",
                            "进度",
                            || false,
                            || false,
                            move || store.toggle_progress(),
                        )),
                ),
        )
        .child(lane_conversation_view(store))
}
