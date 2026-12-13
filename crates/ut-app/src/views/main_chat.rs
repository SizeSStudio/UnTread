//! Global `主对话` route (`console:main`, Direction A v8 quiet editorial layout).

use nsh_core::prelude::*;

use crate::store::AppStore;
use crate::ui;
use crate::views::thread::{inspector_toggle_button, lane_conversation_view};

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
                .h(px(48.0))
                .flex_shrink_0()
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
                // The seat already shows in the sidebar footer; here only the `活页` toggle, as on
                // a project thread (Diff when the lane has edits, else Progress; `⌘\`).
                .child(inspector_toggle_button(store, "main-chat-inspector-toggle")),
        )
        .child(lane_conversation_view(store))
}
