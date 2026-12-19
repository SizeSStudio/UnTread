//! Global `主对话` route (`console:main`, Direction A v8 quiet editorial layout).

use nsh_core::{platform::Os, prelude::*};
use ut_protocol::api::views::ThreadStatus;

use crate::store::AppStore;
use crate::ui;
use crate::ui::controls::{action_button, disclosure, pill_badge, quiet_button};
use crate::views::thread::{cli_escape_menu, inspector_toggle_button, lane_conversation_view};
use crate::views::waiting::thread_inline_waiting_strip;
use ut_client::app_state::{format_clock, format_day_label, local_day};
use ut_protocol::api::policy::MAIN_LANE_ID;

/// Global `主对话` route (`console:main`).
pub(crate) fn main_chat_view(store: AppStore) -> impl IntoElement {
    let show_briefing = signal(false);
    let is_main_lane = computed(move || store.read(|app| app.active_lane.0 == MAIN_LANE_ID));
    let header_title = computed(move || {
        store.read(|app| {
            if app.active_lane.0 == MAIN_LANE_ID {
                return SharedString::from("主对话");
            }
            let title = app
                .active_thread()
                .and_then(|t| t.title.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&app.active_lane.0);
            SharedString::from(title.to_owned())
        })
    });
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
        .child(disclosure(
            move || is_main_lane.get() && show_briefing.get(),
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
                            text(move || header_title.get())
                                .test_id("route-title")
                                .flex_shrink_0()
                                .text_lg()
                                .font_weight(FontWeight::BOLD)
                                .text_color(ui::fg),
                        )
                        .child(when(
                            move || is_archived.get(),
                            || pill_badge("已归档", false),
                        )),
                )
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
                        .child(when(
                            move || is_main_lane.get(),
                            move || {
                                quiet_button(
                                    "main-briefing-toggle",
                                    move || {
                                        SharedString::from(if show_briefing.get() {
                                            "收起早报"
                                        } else {
                                            "早报"
                                        })
                                    },
                                    move || show_briefing.get(),
                                    || false,
                                    move || show_briefing.update(|v| *v = !*v),
                                )
                            },
                        ))
                        .child(cli_escape_menu(store))
                        .child(inspector_toggle_button(store, "main-chat-inspector-toggle")),
                ),
            briefing_panel(store),
        ))
        .child(thread_inline_waiting_strip(store))
        .child(lane_conversation_view(store))
}

// A dated snapshot, never a second live queue. Long reports scroll independently of the draft.
fn briefing_panel(store: AppStore) -> impl IntoElement {
    let has_briefing = computed(move || store.read(|app| app.today_briefing.is_some()));
    let refreshing = computed(move || store.read(|app| app.briefing_refreshing));
    let body = view()
        .test_id("main-briefing")
        .px_4()
        .py_2()
        .gap_2()
        .child(when(
            move || has_briefing.get(),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        text(move || {
                            store.read(|app| {
                                let Some(b) = &app.today_briefing else {
                                    return SharedString::default();
                                };
                                let offset = app.timeline_utc_offset_minutes;
                                SharedString::from(format!(
                                    "{} {} 生成",
                                    format_day_label(
                                        local_day(b.generated_at, offset),
                                        app.timeline_today()
                                    ),
                                    format_clock(b.generated_at, offset)
                                ))
                            })
                        })
                        .text_xs()
                        .text_color(ui::muted_fg),
                    )
                    .child(quiet_button(
                        "briefing-refresh-btn",
                        move || {
                            SharedString::from(if refreshing.get() {
                                "刷新中…"
                            } else {
                                "刷新早报"
                            })
                        },
                        || false,
                        move || refreshing.get() || store.read(|app| app.is_unpaired()),
                        move || store.refresh_briefing(),
                    ))
            },
        ))
        .child(when(
            move || has_briefing.get(),
            move || {
                view()
                    .gap_2()
                    .child(
                        text(move || {
                            store.read(|app| {
                                SharedString::from(
                                    app.today_briefing
                                        .as_ref()
                                        .map(|b| b.verdict.clone())
                                        .unwrap_or_default(),
                                )
                            })
                        })
                        .test_id("briefing-verdict")
                        .text_base()
                        .line_height(px(26.0))
                        .text_color(ui::fg),
                    )
                    .child(when(
                        move || {
                            store.read(|app| {
                                app.today_briefing
                                    .as_ref()
                                    .and_then(|b| b.whisper.as_deref())
                                    .is_some_and(|w| !w.trim().is_empty())
                            })
                        },
                        move || {
                            text(move || {
                                store.read(|app| {
                                    SharedString::from(
                                        app.today_briefing
                                            .as_ref()
                                            .and_then(|b| b.whisper.clone())
                                            .unwrap_or_default(),
                                    )
                                })
                            })
                            .test_id("briefing-whisper")
                            .text_sm()
                            .italic()
                            .text_color(ui::muted_fg)
                        },
                    ))
            },
        ))
        .child(when(
            move || !has_briefing.get(),
            move || {
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        text("还没有早报")
                            .test_id("briefing-empty")
                            .flex_1()
                            .min_w(px(180.0))
                            .text_sm()
                            .text_color(ui::muted_fg),
                    )
                    .child(action_button(
                        "briefing-generate-btn",
                        move || {
                            SharedString::from(if refreshing.get() {
                                "生成中…"
                            } else {
                                "生成早报"
                            })
                        },
                        false,
                        move || refreshing.get() || store.read(|app| app.is_unpaired()),
                        move || store.refresh_briefing(),
                    ))
            },
        ));
    scroll().max_h(px(200.0)).child(body)
}
