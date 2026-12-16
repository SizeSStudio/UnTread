//! Global `主对话` route (`console:main`, Direction A v8 quiet editorial layout).

use nsh_core::{platform::Os, prelude::*};
use ut_protocol::api::views::ThreadStatus;

use crate::store::AppStore;
use crate::ui;
use crate::ui::controls::{pill_badge, quiet_button};
use crate::views::thread::{inspector_toggle_button, lane_conversation_view};

/// Global `主对话` route (`console:main`).
pub(crate) fn main_chat_view(store: AppStore) -> impl IntoElement {
    let is_archived = computed(move || {
        store.read(|app| {
            app.active_thread()
                .is_some_and(|t| t.status == ThreadStatus::Archived)
        })
    });
    let can_toggle_archive = computed(move || {
        store.read(|app| {
            app.active_thread()
                .is_some_and(|t| app.can_toggle_thread_archive(t))
        })
    });
    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    view()
        .flex_1()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .style_when(is_mobile, |s| s.px_3())
                .style_when(!is_mobile, |s| s.px_5())
                .h(px(48.0))
                .flex_shrink_0()
                .border_b_1()
                .border_color(ui::border_color)
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text("主对话")
                                .test_id("route-title")
                                .flex_shrink_0()
                                .text_lg()
                                .font_weight(FontWeight::BOLD)
                                .text_color(ui::fg),
                        )
                        .child(
                            text("与飞书私聊同步 · 跨项目对话")
                                .flex_shrink(1.0)
                                .min_w(px(0.0))
                                .number_of_lines(1)
                                .text_xs()
                                .text_color(ui::muted_fg),
                        )
                        .child(when(
                            move || is_archived.get(),
                            || pill_badge("已归档", false),
                        )),
                )
                // The seat already shows in the sidebar footer; here only the `活页` toggle, as on
                // a project thread (Diff when the lane has edits, else Progress; `⌘\`).
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(when(
                            move || can_toggle_archive.get() && !is_archived.get(),
                            move || {
                                quiet_button(
                                    "thread-archive-btn",
                                    "归档",
                                    || false,
                                    move || store.read(|app| app.is_unpaired()),
                                    move || {
                                        let lane =
                                            store.read_untracked(|app| app.active_lane.clone());
                                        store.set_thread_archived(lane, true);
                                    },
                                )
                            },
                        ))
                        .child(when(
                            move || can_toggle_archive.get() && is_archived.get(),
                            move || {
                                quiet_button(
                                    "thread-unarchive-btn",
                                    "恢复",
                                    || false,
                                    move || store.read(|app| app.is_unpaired()),
                                    move || {
                                        let lane =
                                            store.read_untracked(|app| app.active_lane.clone());
                                        store.set_thread_archived(lane, false);
                                    },
                                )
                            },
                        ))
                        .child(inspector_toggle_button(store, "main-chat-inspector-toggle")),
                ),
        )
        .child(lane_conversation_view(store))
}
