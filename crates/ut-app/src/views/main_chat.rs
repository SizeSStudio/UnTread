//! Global `主对话` route (`console:main`).

use nsh_core::prelude::*;
use ut_client::app_state::format_seat_badge;

use crate::store::AppStore;
use crate::ui::{self, controls::pill_badge};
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
                    text("主对话")
                        .test_id("route-title")
                        .text_xl()
                        .font_weight(FontWeight::BOLD)
                        .text_color(ui::fg),
                )
                .child(pill_badge(
                    move || {
                        store.read(|app| {
                            SharedString::from(format_seat_badge(app.session.store.seat.as_ref()))
                        })
                    },
                    false,
                )),
        )
        .child(lane_conversation_view(store))
}
