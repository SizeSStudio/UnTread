//! Global `主对话` view and shared thread timeline + composer presentation.

use nsh_core::prelude::*;
use ut_client::app_state::{FailedUnsentMessage, format_seat_badge};
use ut_protocol::api::views::{ItemKind, ItemStatus, TimelineItem};

use crate::store::AppStore;
use crate::ui::{
    self,
    composer::{ComposerCallbacks, chat_composer},
    controls::{action_button, empty_state, pill_badge},
    markdown::streaming_markdown_view,
};

fn timeline_item_card(item: ReadSignal<TimelineItem>) -> impl IntoElement {
    let is_user = move || item.with(|i| i.kind == ItemKind::User);
    let is_streaming = move || item.with(|i| i.status == ItemStatus::Streaming);
    let header_label = move || {
        item.with(|i| match i.kind {
            ItemKind::User => SharedString::from("我"),
            ItemKind::Assistant => {
                if let Some(author) = &i.author {
                    SharedString::from(format!("Agent · {}", author.agent))
                } else {
                    SharedString::from("Agent")
                }
            }
            ItemKind::Tool => {
                let title = i
                    .tool
                    .as_ref()
                    .map(|t| t.title.as_str())
                    .unwrap_or("工具调用");
                SharedString::from(format!("工具 · {title}"))
            }
            ItemKind::Thought => SharedString::from("思考"),
            ItemKind::Plan => SharedString::from("计划"),
            ItemKind::Notice => SharedString::from("通知"),
        })
    };

    view()
        .p_4()
        .gap_2()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::border_color)
        .bg(move || {
            if is_user() {
                ui::card_bg()
            } else {
                ui::surface_bg()
            }
        })
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(header_label)
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::muted_fg),
                )
                .child(when(is_streaming, || pill_badge("输出中", true))),
        )
        .child(when(
            move || item.with(|i| i.tool.is_some()),
            move || {
                view().gap_1().child(
                    text(move || {
                        item.with(|i| {
                            let summary = i
                                .tool
                                .as_ref()
                                .and_then(|t| {
                                    t.output_summary.as_deref().or(t.input_summary.as_deref())
                                })
                                .unwrap_or("");
                            SharedString::from(summary.to_owned())
                        })
                    })
                    .text_sm()
                    .text_color(ui::fg),
                )
            },
        ))
        .child(when(
            move || item.with(|i| i.text.as_ref().is_some_and(|t| !t.is_empty())),
            move || {
                streaming_markdown_view(
                    move || item.with(|i| i.text.clone().unwrap_or_default()),
                    is_streaming,
                )
            },
        ))
        .child(when(
            move || item.with(|i| !i.attachments.is_empty()),
            move || {
                pill_badge(
                    move || {
                        item.with(|i| {
                            SharedString::from(format!("附件 {} 个", i.attachments.len()))
                        })
                    },
                    false,
                )
            },
        ))
}

fn failed_unsent_card(store: AppStore, entry: ReadSignal<FailedUnsentMessage>) -> impl IntoElement {
    let entry_val = entry.get_untracked();
    let entry_id = entry_val.id;
    let lane_retry = entry_val.lane.clone();
    let lane_discard = entry_val.lane;
    let retry_id = format!("unsent-retry-{entry_id}");
    let discard_id = format!("unsent-discard-{entry_id}");

    view()
        .p_4()
        .gap_2()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(pill_badge("未发出", true))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(action_button(
                            &retry_id,
                            "重发",
                            true,
                            || false,
                            move || store.retry_failed_unsent(lane_retry.clone(), entry_id),
                        ))
                        .child(action_button(
                            &discard_id,
                            "放弃",
                            false,
                            || false,
                            move || store.discard_failed_unsent(lane_discard.clone(), entry_id),
                        )),
                ),
        )
        .child(
            text(move || entry.with(|e| SharedString::from(format!("失败原因：{}", e.error))))
                .text_xs()
                .text_color(ui::muted_fg),
        )
        .child(when(
            move || entry.with(|e| !e.text.is_empty()),
            move || {
                text(move || entry.with(|e| SharedString::from(e.text.clone())))
                    .text_base()
                    .text_color(ui::fg)
            },
        ))
        .child(when(
            move || entry.with(|e| !e.attachments.is_empty()),
            move || {
                pill_badge(
                    move || {
                        entry.with(|e| {
                            let names: Vec<&str> =
                                e.attachments.iter().map(|a| a.name.as_str()).collect();
                            SharedString::from(format!(
                                "附件 {} 个：{}",
                                e.attachments.len(),
                                names.join("、")
                            ))
                        })
                    },
                    false,
                )
            },
        ))
}

/// Shared timeline + composer area rendered for both global `主对话` and project threads.
pub(crate) fn lane_conversation_view(store: AppStore) -> impl IntoElement {
    let items = computed(move || {
        store.read(|app| app.session.store.items_for_lane(&app.active_lane).to_vec())
    });
    let unsent_items =
        computed(move || store.read(|app| app.failed_unsent_for_lane(&app.active_lane).to_vec()));

    let callbacks = ComposerCallbacks {
        on_change: move |text: &str| {
            let owned = text.to_owned();
            store.mutate(|app| app.composer.set_draft(owned));
        },
        on_composition: move |composing: bool, text: &str| {
            let owned = text.to_owned();
            store.mutate(|app| app.composer.set_composition(composing, owned));
        },
        on_submit: move || store.submit_composer(),
        on_paste_file: move |name: String, mime: String, size_bytes: u64, bytes: Vec<u8>| {
            store.mutate(|app| {
                app.composer
                    .add_attachment_with_bytes(name, mime, size_bytes, bytes);
            });
        },
        on_remove_attachment: move |id: u64| {
            store.mutate(|app| app.composer.remove_attachment(id));
        },
    };

    view()
        .flex_1()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .child(
            scroll().flex_1().child(
                view()
                    .p_4()
                    .gap_3()
                    .child(when(
                        move || {
                            items.with(|list| list.is_empty())
                                && unsent_items.with(|list| list.is_empty())
                        },
                        || empty_state("暂无消息，直接发一句开始"),
                    ))
                    .child(each(
                        items,
                        |it: &TimelineItem| it.id.0.clone(),
                        |it, _| timeline_item_card(it),
                    ))
                    .child(each(
                        unsent_items,
                        |e: &FailedUnsentMessage| e.id.to_string(),
                        move |entry, _| failed_unsent_card(store, entry),
                    )),
            ),
        )
        .child(chat_composer(
            move || store.read(|app| app.composer.draft.clone()),
            move || store.read(|app| app.composer.composing),
            move || store.read(|app| app.can_send_active_lane() && app.composer.can_submit()),
            move || store.read(|app| app.composer.attachments.clone()),
            callbacks,
        ))
}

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
