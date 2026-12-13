//! Quiet editorial thread workspace: parallel multi-thread strip, live streaming Markdown,
//! collapsible tool traces opening Diff in the right-hand `活页`, D26 native `<WebView>` HTML
//! preview with OS-browser fallback, agent switcher, stop/resume, and composer (12 §5.1, D26).

use nsh_core::prelude::*;
use ut_client::app_state::{
    FailedUnsentMessage, InspectorState, SourceFilter, SourceStackItem, ThreadArtifactTab,
    format_thread_status,
};
use ut_client::diff_parser::extract_html_paths;
use ut_protocol::api::types::LaneId;
use ut_protocol::api::views::{ItemKind, ItemStatus, ThreadStatus, TimelineItem};

use crate::store::AppStore;
use crate::ui::{
    self,
    composer::{ComposerCallbacks, chat_composer},
    controls::{
        action_button, chip_button, empty_state, pill_badge, quiet_button, section_label,
        status_dot,
    },
    markdown::streaming_markdown_view,
};
use crate::views::waiting::thread_inline_waiting_strip;

/// Tool titles and summaries carry raw agent paths (`../../../../src/x.rs`, `/Users/<me>/…`): show
/// them relative, with the home directory as `~`.
fn tidy_paths(raw: &str) -> String {
    raw.split(' ')
        .map(|tok| {
            if !tok.contains('/') {
                return tok.to_owned();
            }
            let mut t = tok;
            while let Some(rest) = t.strip_prefix("../").or_else(|| t.strip_prefix("./")) {
                t = rest;
            }
            for home in ["/Users/", "/home/"] {
                if let Some(rest) = t.strip_prefix(home)
                    && let Some((_, tail)) = rest.split_once('/')
                {
                    return format!("~/{tail}");
                }
            }
            t.to_owned()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// One quiet line per tool call (`› 编辑 src/x.rs · 摘要 · 1 个文件 +3 -1  详情`); the raw payload
/// unfolds under `详情`.
fn tool_call_section(store: AppStore, item: ReadSignal<TimelineItem>) -> impl IntoElement {
    let item_id = item.get_untracked().id;
    let id_for_check = item_id.clone();
    let id_for_toggle = item_id.clone();
    let toggle_test_id = format!("tool-toggle-{}", item_id.0);
    let diff_test_id = format!("tool-open-diff-{}", item_id.0);
    let row_test_id = format!("tool-row-{}", item_id.0);
    let is_expanded =
        computed(move || store.read(|app| app.expanded_tools.contains(&id_for_check)));

    let stat_text = move || {
        item.with(|i| {
            let Some(diff) = i.tool.as_ref().and_then(|t| t.diff.as_ref()) else {
                return SharedString::default();
            };
            let add: u32 = diff.files.iter().map(|f| f.added).sum();
            let rem: u32 = diff.files.iter().map(|f| f.removed).sum();
            SharedString::from(format!("{} 个文件 +{add} -{rem}", diff.files.len()))
        })
    };

    view()
        .gap_1()
        .child(
            view()
                .test_id(&row_test_id)
                .flex_row()
                .items_center()
                .gap_2()
                .min_h(px(24.0))
                .child(text("›").text_xs().text_color(ui::muted_fg))
                .child(
                    text(move || {
                        item.with(|i| {
                            let tool = i.tool.as_ref();
                            let title = tool.map(|t| t.title.as_str()).unwrap_or("工具调用");
                            let summary = tool
                                .and_then(|t| {
                                    t.output_summary.as_deref().or(t.input_summary.as_deref())
                                })
                                .map(str::trim)
                                .filter(|s| !s.is_empty() && *s != title.trim());
                            SharedString::from(match summary {
                                Some(sum) => format!("{} · {}", tidy_paths(title), tidy_paths(sum)),
                                None => tidy_paths(title),
                            })
                        })
                    })
                    .flex_1()
                    .min_w(px(0.0))
                    .text_xs()
                    .number_of_lines(1)
                    .text_color(ui::muted_fg),
                )
                .child(text(stat_text).text_xs().text_color(ui::muted_fg))
                .child(quiet_button(
                    &toggle_test_id,
                    move || {
                        if is_expanded.get() {
                            SharedString::from("收起")
                        } else {
                            SharedString::from("详情")
                        }
                    },
                    move || is_expanded.get(),
                    || false,
                    move || store.toggle_tool_expanded(id_for_toggle.clone()),
                )),
        )
        .child(when(
            move || is_expanded.get(),
            move || {
                let first_file = item.with_untracked(|i| {
                    i.tool
                        .as_ref()
                        .and_then(|t| t.locations.first())
                        .map(|loc| loc.path.clone())
                });
                let has_diff =
                    item.with_untracked(|i| i.tool.as_ref().is_some_and(|t| t.diff.is_some()));
                let diff_btn_id = diff_test_id.clone();

                view()
                    .p_3()
                    .gap_2()
                    .rounded(ui::radius)
                    .bg(ui::card_bg)
                    .border_1()
                    .border_color(ui::border_color)
                    .child(
                        text(move || {
                            item.with(|i| {
                                let input = i
                                    .tool
                                    .as_ref()
                                    .and_then(|t| t.input_summary.as_deref())
                                    .unwrap_or("无参数摘要");
                                SharedString::from(format!("输入：{}", tidy_paths(input)))
                            })
                        })
                        .text_xs()
                        .text_color(ui::muted_fg),
                    )
                    .child(
                        text(move || {
                            item.with(|i| {
                                let locs: Vec<String> = i
                                    .tool
                                    .as_ref()
                                    .map(|t| {
                                        t.locations
                                            .iter()
                                            .map(|l| match l.line {
                                                Some(ln) => format!("{}:{ln}", tidy_paths(&l.path)),
                                                None => tidy_paths(&l.path),
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if locs.is_empty() {
                                    SharedString::default()
                                } else {
                                    SharedString::from(format!("位置：{}", locs.join(" · ")))
                                }
                            })
                        })
                        .text_xs()
                        .text_color(ui::fg),
                    )
                    .child(when(
                        move || has_diff,
                        move || {
                            let target = first_file.clone();
                            action_button(
                                &diff_btn_id,
                                "在右侧活页看 Diff",
                                true,
                                || false,
                                move || store.open_diff_inspector(target.clone()),
                            )
                        },
                    ))
            },
        ))
}

/// D26 HTML artifact action bar: clicking the primary artifact button previews the standalone
/// HTML inside the right-hand `活页` sandboxed `<WebView>`, with a companion "外部浏览器" button.
fn html_artifacts_bar(store: AppStore, item: ReadSignal<TimelineItem>) -> impl IntoElement {
    let html_paths = computed(move || {
        item.with(|i| {
            i.text
                .as_deref()
                .map(extract_html_paths)
                .unwrap_or_default()
        })
    });

    when(
        move || html_paths.with(|list| !list.is_empty()),
        move || {
            view().flex_row().flex_wrap().gap_2().child(each(
                html_paths,
                |p: &String| p.clone(),
                move |path_sig, idx| {
                    let path_val = path_sig.get_untracked();
                    let path_preview = path_val.clone();
                    let path_browser = path_val.clone();
                    let idx_num = idx.get_untracked();
                    let preview_btn_id = format!("open-html-btn-{idx_num}");
                    let browser_btn_id = format!("open-html-browser-btn-{idx_num}");

                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(action_button(
                            &preview_btn_id,
                            format!("在活页预览 {path_val}"),
                            false,
                            || false,
                            move || store.open_html_artifact_inspector(path_preview.clone()),
                        ))
                        .child(quiet_button(
                            &browser_btn_id,
                            "外部浏览器",
                            || false,
                            || false,
                            move || store.open_html_in_browser(path_browser.clone()),
                        ))
                },
            ))
        },
    )
}

/// Renders one timeline item in Direction A v8 quiet editorial styling.
pub(crate) fn timeline_item_card(
    store: AppStore,
    item: ReadSignal<TimelineItem>,
) -> impl IntoElement {
    let kind = item.get_untracked().kind;
    let is_streaming = move || item.with(|i| i.status == ItemStatus::Streaming);
    let has_tool = move || item.with(|i| i.tool.is_some());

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

    if kind == ItemKind::User {
        return view()
            .w_full()
            .items_end()
            .child(
                view()
                    .max_w(px(620.0))
                    .px_4()
                    .py_2p5()
                    .gap_1p5()
                    .rounded(px(10.0))
                    .bg(ui::muted_bg)
                    .child(when(
                        move || item.with(|i| i.text.as_ref().is_some_and(|t| !t.is_empty())),
                        move || {
                            text(move || {
                                item.with(|i| {
                                    SharedString::from(i.text.clone().unwrap_or_default())
                                })
                            })
                            .text_sm()
                            .line_height(px(22.0))
                            .text_color(ui::fg)
                        },
                    ))
                    .child(when(
                        move || item.with(|i| !i.attachments.is_empty()),
                        move || {
                            pill_badge(
                                move || {
                                    item.with(|i| {
                                        SharedString::from(format!(
                                            "附件 {} 个",
                                            i.attachments.len()
                                        ))
                                    })
                                },
                                false,
                            )
                        },
                    )),
            )
            .into_element();
    }

    if kind == ItemKind::Tool {
        return view()
            .child(when(has_tool, move || tool_call_section(store, item)))
            .into_element();
    }

    // Reasoning stays folded behind one muted line; unfolded it reads as a footnote, not as the
    // answer (`text_xs`, muted ink).
    if kind == ItemKind::Thought {
        let open = signal(false);
        let toggle_id = format!("thought-toggle-{}", item.get_untracked().id.0);
        let body_id = format!("thought-body-{}", item.get_untracked().id.0);
        return view()
            .gap_1()
            .child(
                text(move || {
                    SharedString::from(if open.get() {
                        "▾ 思考过程"
                    } else {
                        "▸ 思考过程"
                    })
                })
                .test_id(&toggle_id)
                .role(AccessibilityRole::Button)
                .label("展开或收起思考过程")
                .on_press(move || open.update(|o| *o = !*o))
                .text_xs()
                .text_color(ui::muted_fg),
            )
            .child(when(
                move || open.get(),
                move || {
                    text(move || {
                        item.with(|i| SharedString::from(i.text.clone().unwrap_or_default()))
                    })
                    .test_id(&body_id)
                    .pl_3()
                    .text_xs()
                    .line_height(px(18.0))
                    .text_color(ui::muted_fg)
                },
            ))
            .into_element();
    }

    view()
        .py_2()
        .gap_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    text(header_label)
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::muted_fg),
                )
                .child(when(is_streaming, || {
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(status_dot(ui::status_online_color))
                        .child(text("输出中").text_xs().text_color(ui::status_online_color))
                })),
        )
        .child(when(has_tool, move || tool_call_section(store, item)))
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
        .child(html_artifacts_bar(store, item))
        .into_element()
}

/// Parallel multi-thread strip allowing instant switching across concurrent threads.
fn open_threads_strip(store: AppStore) -> impl IntoElement {
    let open = computed(move || store.read(|app| app.open_threads.clone()));

    when(
        move || open.with(|list| !list.is_empty()),
        move || {
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap_1p5()
                .px_4()
                .py_1p5()
                .border_b_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(section_label("并行线程"))
                .child(each(
                    open,
                    |id: &LaneId| id.0.clone(),
                    move |lane_sig, _| {
                        let lane = lane_sig.get_untracked();
                        let lane_sel = lane.clone();
                        let lane_press = lane.clone();
                        let lane_close = lane.clone();
                        let lane_title = lane.clone();
                        let tab_id = format!("open-tab-{}", lane.0);
                        let close_id = format!("close-tab-{}", lane.0);
                        let active =
                            computed(move || store.read(|app| app.active_lane == lane_sel));

                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_0p5()
                            .rounded(ui::radius)
                            .border_1()
                            .border_color(ui::border_color)
                            .bg(move || {
                                if active.get() {
                                    ui::surface_bg()
                                } else {
                                    ui::card_bg()
                                }
                            })
                            .child(
                                text(move || {
                                    store.read(|app| {
                                        app.session
                                            .store
                                            .threads
                                            .get(&lane_title)
                                            .and_then(|t| t.title.clone())
                                            .map(SharedString::from)
                                            .unwrap_or_else(|| {
                                                SharedString::from(lane_title.0.clone())
                                            })
                                    })
                                })
                                .test_id(&tab_id)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::fg)
                                .on_press(move || store.select_thread(lane_press.clone())),
                            )
                            .child(
                                text("×")
                                    .test_id(&close_id)
                                    .text_xs()
                                    .px_1()
                                    .text_color(ui::muted_fg)
                                    .on_press(move || store.close_open_thread(lane_close.clone())),
                            )
                    },
                ))
        },
    )
}

fn failed_unsent_card(store: AppStore, entry: ReadSignal<FailedUnsentMessage>) -> impl IntoElement {
    let entry_val = entry.get_untracked();
    let entry_id = entry_val.id;
    let lane_retry = entry_val.lane.clone();
    let lane_discard = entry_val.lane;
    let retry_id = format!("unsent-retry-{entry_id}");
    let discard_id = format!("unsent-discard-{entry_id}");

    view()
        .p_3()
        .gap_2()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::status_danger_color)
        .bg(ui::status_danger_soft)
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
                        .gap_1p5()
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
                .text_color(ui::status_danger_color),
        )
        .child(when(
            move || entry.with(|e| !e.text.is_empty()),
            move || {
                text(move || entry.with(|e| SharedString::from(e.text.clone())))
                    .text_sm()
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

pub(crate) fn source_stack_view(
    store: AppStore,
    items: Memo<Vec<SourceStackItem>>,
    expanded: Memo<bool>,
    filter: Memo<SourceFilter>,
) -> impl IntoElement {
    view()
        .test_id("source-stack")
        .gap_2()
        .child(quiet_button(
            "source-stack-toggle",
            move || {
                SharedString::from(format!(
                    "{} 个来源 · KB / 消息 / 文件",
                    items.with(Vec::len)
                ))
            },
            move || expanded.get(),
            || false,
            move || store.toggle_source_stack(),
        ))
        .child(when(
            move || expanded.get(),
            move || {
                view()
                    .gap_2()
                    .child(
                        view()
                            .flex_row()
                            .gap_1p5()
                            .child(chip_button(
                                "source-filter-all",
                                SourceFilter::All.label(),
                                move || filter.get() == SourceFilter::All,
                                move || store.set_source_filter(SourceFilter::All),
                            ))
                            .child(chip_button(
                                "source-filter-kb",
                                SourceFilter::KnowledgeBase.label(),
                                move || filter.get() == SourceFilter::KnowledgeBase,
                                move || store.set_source_filter(SourceFilter::KnowledgeBase),
                            ))
                            .child(chip_button(
                                "source-filter-messages",
                                SourceFilter::Messages.label(),
                                move || filter.get() == SourceFilter::Messages,
                                move || store.set_source_filter(SourceFilter::Messages),
                            ))
                            .child(chip_button(
                                "source-filter-files",
                                SourceFilter::Files.label(),
                                move || filter.get() == SourceFilter::Files,
                                move || store.set_source_filter(SourceFilter::Files),
                            )),
                    )
                    .child(each(
                        items,
                        |i: &SourceStackItem| i.id.clone(),
                        |i_sig, _| {
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .border_b_1()
                                .border_color(ui::border_color)
                                .child(
                                    text(move || {
                                        i_sig.with(|i| {
                                            SharedString::from(format!("{} · {}", i.title, i.kind))
                                        })
                                    })
                                    .text_xs()
                                    .text_color(ui::fg),
                                )
                                .child(
                                    text(move || {
                                        i_sig.with(|i| SharedString::from(i.detail.clone()))
                                    })
                                    .text_xs()
                                    .text_color(ui::muted_fg),
                                )
                        },
                    ))
            },
        ))
}

/// Shared centered editorial timeline + composer area rendered for both `主对话` and project threads.
pub(crate) fn lane_conversation_view(store: AppStore) -> impl IntoElement {
    let items = computed(move || {
        store.read(|app| app.session.store.items_for_lane(&app.active_lane).to_vec())
    });
    let unsent_items =
        computed(move || store.read(|app| app.failed_unsent_for_lane(&app.active_lane).to_vec()));
    let source_items =
        computed(move || store.read(|app| app.filtered_source_stack_for_active_context()));
    let source_expanded = computed(move || store.read(|app| app.source_stack_expanded));
    let source_filter = computed(move || store.read(|app| app.source_filter));

    let callbacks = ComposerCallbacks {
        on_change: move |text: &str| {
            let owned = text.to_owned();
            store.mutate(|app| {
                if !app.is_unpaired() {
                    app.composer.set_draft(owned);
                }
            });
        },
        on_composition: move |composing: bool, text: &str| {
            let owned = text.to_owned();
            store.mutate(|app| {
                if !app.is_unpaired() {
                    app.composer.set_composition(composing, owned);
                }
            });
        },
        on_submit: move || store.submit_composer(),
        on_paste_file: move |name: String, mime: String, size_bytes: u64, bytes: Vec<u8>| {
            store.mutate(|app| {
                if !app.is_unpaired() {
                    app.composer
                        .add_attachment_with_bytes(name, mime, size_bytes, bytes);
                }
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
        .child(when(
            move || store.read(|app| app.notice.is_some()),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_1()
                    .bg(ui::card_bg)
                    .border_b_1()
                    .border_color(ui::border_color)
                    .child(
                        text(move || {
                            store.read(|app| {
                                SharedString::from(app.notice.clone().unwrap_or_default())
                            })
                        })
                        .test_id("workspace-notice")
                        .flex_1()
                        .min_w(px(0.0))
                        .text_xs()
                        .text_color(ui::muted_fg),
                    )
                    .child(quiet_button(
                        "workspace-notice-dismiss",
                        "×",
                        || false,
                        || false,
                        move || store.dismiss_notice(),
                    ))
            },
        ))
        .child(
            scroll().flex_1().child(
                view().w_full().items_center().px_5().py_5().child(
                    view()
                        .w_full()
                        .max_w(px(800.0))
                        .gap_4()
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
                            move |it, _| timeline_item_card(store, it),
                        ))
                        .child(each(
                            unsent_items,
                            |e: &FailedUnsentMessage| e.id.to_string(),
                            move |entry, _| failed_unsent_card(store, entry),
                        ))
                        .child(source_stack_view(
                            store,
                            source_items,
                            source_expanded,
                            source_filter,
                        )),
                ),
            ),
        )
        .child(when(
            move || store.read(|app| !app.can_send_active_lane()),
            move || {
                view()
                    .px_4()
                    .py_2()
                    .bg(ui::status_danger_soft)
                    .border_t_1()
                    .border_color(ui::border_color)
                    .child(
                        text(move || {
                            store.read(|app| {
                                if app.is_unpaired() {
                                    SharedString::from(
                                        "本机已解除配对：输入与发送已禁用，请前往「配对」重新配对",
                                    )
                                } else {
                                    SharedString::from(
                                        "席位受阻：当前席位线程只读，等待首选节点或主 agent 恢复",
                                    )
                                }
                            })
                        })
                        .test_id("seat-blocked-banner")
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::status_danger_color),
                    )
            },
        ))
        .child(chat_composer(
            move || store.read(|app| app.composer.draft.clone()),
            move || store.read(|app| app.composer.composing),
            move || store.read(|app| app.is_unpaired()),
            move || store.read(|app| app.can_send_active_lane() && app.composer.can_submit()),
            move || store.read(|app| app.composer.attachments.clone()),
            callbacks,
        ))
}

/// Project thread workspace under the `<项目> / <线程>` breadcrumb (which carries the title):
/// parallel thread strip, quiet toolbar (routing Diff & Progress into the unified right-hand
/// `活页`), inline pending strip, and centered conversation stream.
pub(crate) fn thread_workspace_view(store: AppStore) -> impl IntoElement {
    let diff_open = computed(move || {
        store.read(|app| {
            matches!(
                app.inspector,
                Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Diff))
            )
        })
    });
    let progress_open = computed(move || {
        store.read(|app| {
            matches!(
                app.inspector,
                Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Progress))
            )
        })
    });
    let is_running = computed(move || {
        store.read(|app| {
            app.active_thread()
                .is_some_and(|t| t.status == ThreadStatus::Running)
        })
    });

    view()
        .flex_1()
        .min_w(px(0.0))
        .child(open_threads_strip(store))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .px_4()
                .py_2()
                .gap_2()
                .border_b_1()
                .border_color(ui::border_color)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(pill_badge(
                            move || {
                                store.read(|app| {
                                    let Some(t) = app.active_thread() else {
                                        return SharedString::default();
                                    };
                                    let status = format_thread_status(t.status);
                                    let agent = t
                                        .agent_override
                                        .as_ref()
                                        .map(|a| a.agent.0.as_str())
                                        .unwrap_or("默认");
                                    SharedString::from(format!("{status} · {agent}"))
                                })
                            },
                            false,
                        ))
                        .child(when(
                            move || {
                                store.read(|app| {
                                    app.active_thread()
                                        .and_then(|t| t.workdir.as_ref())
                                        .and_then(|w| w.branch.as_ref())
                                        .is_some()
                                })
                            },
                            move || {
                                pill_badge(
                                    move || {
                                        store.read(|app| {
                                            app.active_thread()
                                                .and_then(|t| t.workdir.as_ref())
                                                .map(|w| {
                                                    let br = w.branch.as_deref().unwrap_or("HEAD");
                                                    if w.worktree {
                                                        SharedString::from(format!(
                                                            "{br} · worktree"
                                                        ))
                                                    } else {
                                                        SharedString::from(br.to_owned())
                                                    }
                                                })
                                                .unwrap_or_default()
                                        })
                                    },
                                    false,
                                )
                            },
                        )),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap_1p5()
                        .child(quiet_button(
                            "agent-opt-default",
                            "默认",
                            || false,
                            move || store.read(|app| app.is_unpaired()),
                            move || store.set_active_thread_agent(None),
                        ))
                        .child(quiet_button(
                            "agent-opt-claude",
                            "切 Claude",
                            || false,
                            move || store.read(|app| app.is_unpaired()),
                            move || store.set_active_thread_agent(Some("claude-agent-acp")),
                        ))
                        .child(quiet_button(
                            "run-toggle-btn",
                            move || {
                                if is_running.get() {
                                    SharedString::from("停止")
                                } else {
                                    SharedString::from("继续")
                                }
                            },
                            move || is_running.get(),
                            move || store.read(|app| app.is_unpaired()),
                            move || {
                                if is_running.get() {
                                    store.stop_active_run();
                                } else {
                                    store.resume_active_run();
                                }
                            },
                        ))
                        .child(quiet_button(
                            "toggle-progress-btn",
                            "进度",
                            move || progress_open.get(),
                            || false,
                            move || store.toggle_progress(),
                        ))
                        .child(quiet_button(
                            "toggle-diff-panel-btn",
                            move || {
                                if diff_open.get() {
                                    SharedString::from("收起 Diff")
                                } else {
                                    SharedString::from("Diff")
                                }
                            },
                            move || diff_open.get(),
                            || false,
                            move || store.toggle_diff_panel(),
                        ))
                        .child(when(
                            move || store.read(|app| app.show_demo_controls),
                            move || {
                                quiet_button(
                                    "stream-sim-btn",
                                    "流式探针",
                                    || false,
                                    || false,
                                    move || store.simulate_live_stream(),
                                )
                            },
                        )),
                ),
        )
        .child(thread_inline_waiting_strip(store))
        .child(lane_conversation_view(store))
}

#[cfg(test)]
mod tests {
    use super::tidy_paths;

    #[test]
    fn tool_paths_drop_relative_climbs_and_home_prefixes() {
        assert_eq!(
            tidy_paths("编辑 ../../../../src/scheduler/overnight.rs"),
            "编辑 src/scheduler/overnight.rs"
        );
        assert_eq!(
            tidy_paths("读取 /Users/demo/work/app/main.rs"),
            "读取 ~/work/app/main.rs"
        );
        assert_eq!(tidy_paths("运行 cargo test"), "运行 cargo test");
    }
}
