//! Rich thread workspace: parallel multi-thread strip, live streaming Markdown, collapsible
//! tool calls, unified/split Diff inspector, progress drawer, agent switcher, and OS-browser HTML opener.

use nsh_core::prelude::*;
use ut_client::app_state::{FailedUnsentMessage, format_thread_status};
use ut_client::diff_parser::{ParsedFileDiff, extract_html_paths};
use ut_client::workbench::DiffViewMode;
use ut_protocol::api::types::LaneId;
use ut_protocol::api::views::{ItemKind, ItemStatus, ThreadStatus, TimelineItem};

use crate::store::AppStore;
use crate::ui::{
    self,
    composer::{ComposerCallbacks, chat_composer},
    controls::{action_button, empty_state, pill_badge, section_label},
    diff::code_diff_view,
    markdown::streaming_markdown_view,
};
use crate::views::waiting::thread_inline_waiting_strip;

fn tool_call_section(store: AppStore, item: ReadSignal<TimelineItem>) -> impl IntoElement {
    let item_id = item.get_untracked().id;
    let id_for_check = item_id.clone();
    let id_for_toggle = item_id.clone();
    let toggle_test_id = format!("tool-toggle-{}", item_id.0);
    let diff_test_id = format!("tool-open-diff-{}", item_id.0);
    let is_expanded =
        computed(move || store.read(|app| app.expanded_tools.contains(&id_for_check)));

    let stat_badge = move || {
        item.with(|i| {
            let Some(tool) = &i.tool else {
                return SharedString::default();
            };
            if let Some(diff) = &tool.diff {
                let add: u32 = diff.files.iter().map(|f| f.added).sum();
                let rem: u32 = diff.files.iter().map(|f| f.removed).sum();
                SharedString::from(format!("{} 个文件 · +{add} -{rem}", diff.files.len()))
            } else {
                SharedString::from(tool.kind.clone().unwrap_or_else(|| "tool".to_owned()))
            }
        })
    };

    view()
        .gap_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    text(move || {
                        item.with(|i| {
                            let summary = i
                                .tool
                                .as_ref()
                                .and_then(|t| {
                                    t.output_summary.as_deref().or(t.input_summary.as_deref())
                                })
                                .unwrap_or("执行完成");
                            SharedString::from(summary.to_owned())
                        })
                    })
                    .text_sm()
                    .text_color(ui::fg),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(pill_badge(stat_badge, false))
                        .child(action_button(
                            &toggle_test_id,
                            move || {
                                if is_expanded.get() {
                                    "收起"
                                } else {
                                    "详情"
                                }
                            },
                            false,
                            || false,
                            move || store.toggle_tool_expanded(id_for_toggle.clone()),
                        )),
                ),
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
                                SharedString::from(format!("输入：{input}"))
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
                                                Some(ln) => format!("{}:{ln}", l.path),
                                                None => l.path.clone(),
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
                                "在右侧打开 Diff",
                                true,
                                || false,
                                move || store.open_diff_for_file(target.clone()),
                            )
                        },
                    ))
            },
        ))
}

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
                    let btn_id = format!("open-html-btn-{}", idx.get_untracked());
                    action_button(
                        &btn_id,
                        format!("用浏览器打开 {path_val}"),
                        false,
                        || false,
                        move || store.open_html_in_browser(path_val.clone()),
                    )
                },
            ))
        },
    )
}

/// Renders one timeline item (user input, assistant reply, live tool call, thought, plan, notice).
pub(crate) fn timeline_item_card(
    store: AppStore,
    item: ReadSignal<TimelineItem>,
) -> impl IntoElement {
    let is_user = move || item.with(|i| i.kind == ItemKind::User);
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
                .gap_2()
                .px_4()
                .py_2()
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
                            .py_1()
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

fn progress_drawer(store: AppStore) -> impl IntoElement {
    when(
        move || store.read(|app| app.show_progress),
        move || {
            view()
                .px_4()
                .py_3()
                .gap_1()
                .border_b_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(section_label("进度记录（12 §4.7）"))
                .child(
                    text(move || {
                        store.read(|app| {
                            let Some(p) = app.session.store.progress_by_lane.get(&app.active_lane)
                            else {
                                return SharedString::from("当前线程暂无进度记录");
                            };
                            SharedString::from(format!(
                                "目标：{} · 已完成：{} · 下一步：{} · 约束：{}",
                                p.goal, p.done, p.next, p.constraints
                            ))
                        })
                    })
                    .test_id("progress-summary")
                    .text_sm()
                    .text_color(ui::fg),
                )
        },
    )
}

fn diff_inspector_panel(store: AppStore) -> impl IntoElement {
    let files = computed(move || store.read(|app| app.active_lane_diffs()));

    view()
        .w(px(460.0))
        .min_w(px(320.0))
        .border_l_1()
        .border_color(ui::border_color)
        .bg(ui::surface_bg)
        .p_3()
        .gap_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("变更 Diff")
                        .test_id("diff-inspector-title")
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg),
                )
                .child(action_button(
                    "toggle-diff-mode-btn",
                    move || match store.read(|app| app.diff_mode) {
                        DiffViewMode::Split => "Split",
                        DiffViewMode::Unified => "Unified",
                    },
                    false,
                    || false,
                    move || store.toggle_diff_mode(),
                )),
        )
        .child(view().flex_row().flex_wrap().gap_1().child(each(
            files,
            |f: &ParsedFileDiff| f.path.clone(),
            move |f_sig, idx| {
                let path = f_sig.get_untracked().path;
                let path_press = path.clone();
                let btn_id = format!("diff-file-{}", idx.get_untracked());
                action_button(
                    &btn_id,
                    move || {
                        f_sig.with(|f| {
                            SharedString::from(format!("{} (+{} -{})", f.path, f.added, f.removed))
                        })
                    },
                    false,
                    || false,
                    move || store.select_diff_file(path_press.clone()),
                )
            },
        )))
        .child(when(
            move || store.read(|app| app.selected_parsed_diff().is_none()),
            || empty_state("当前线程暂无代码变更"),
        ))
        .child(when(
            move || store.read(|app| app.selected_parsed_diff().is_some()),
            move || {
                code_diff_view(
                    move || {
                        store.read(|app| {
                            app.selected_parsed_diff()
                                .map(|d| SharedString::from(d.old_text))
                                .unwrap_or_default()
                        })
                    },
                    move || {
                        store.read(|app| {
                            app.selected_parsed_diff()
                                .map(|d| SharedString::from(d.new_text))
                                .unwrap_or_default()
                        })
                    },
                    move || {
                        store.read(|app| {
                            app.selected_parsed_diff()
                                .map(|d| SharedString::from(d.language))
                        })
                    },
                    move || store.read(|app| app.diff_mode),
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
                    .px_4()
                    .py_2()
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
                        .text_xs()
                        .text_color(ui::muted_fg),
                    )
            },
        ))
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
                        move |it, _| timeline_item_card(store, it),
                    ))
                    .child(each(
                        unsent_items,
                        |e: &FailedUnsentMessage| e.id.to_string(),
                        move |entry, _| failed_unsent_card(store, entry),
                    )),
            ),
        )
        .child(when(
            move || store.read(|app| !app.can_send_active_lane()),
            move || {
                view()
                    .px_4()
                    .py_2()
                    .bg(ui::card_bg)
                    .border_t_1()
                    .border_color(ui::border_color)
                    .child(
                        text(move || {
                            store.read(|app| {
                                if app.is_unpaired() {
                                    SharedString::from(
                                        "本机已解除配对：输入与发送已禁用，请前往「配对 · 连接」重新配对",
                                    )
                                } else {
                                    SharedString::from(
                                        "席位受阻：当前席位线程只读，等待首选节点或主 agent 恢复",
                                    )
                                }
                            })
                        })
                        .test_id("seat-blocked-banner")
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::fg),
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

/// Complete project thread workspace: parallel thread strip, toolbar, progress drawer, timeline, and Diff inspector.
pub(crate) fn thread_workspace_view(store: AppStore) -> impl IntoElement {
    let show_diff = computed(move || store.read(|app| app.show_diff));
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
                        .child(
                            text(move || {
                                store.read(|app| {
                                    app.active_thread()
                                        .and_then(|t| t.title.clone())
                                        .map(SharedString::from)
                                        .unwrap_or_else(|| SharedString::from("未选择线程"))
                                })
                            })
                            .test_id("active-thread-title")
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::fg),
                        )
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
                        .gap_2()
                        .child(action_button(
                            "agent-opt-default",
                            "默认",
                            false,
                            move || store.read(|app| app.is_unpaired()),
                            move || store.set_active_thread_agent(None),
                        ))
                        .child(action_button(
                            "agent-opt-claude",
                            "切 Claude",
                            false,
                            move || store.read(|app| app.is_unpaired()),
                            move || store.set_active_thread_agent(Some("claude-agent-acp")),
                        ))
                        .child(action_button(
                            "run-toggle-btn",
                            move || if is_running.get() { "停止" } else { "继续" },
                            false,
                            move || store.read(|app| app.is_unpaired()),
                            move || {
                                if is_running.get() {
                                    store.stop_active_run();
                                } else {
                                    store.resume_active_run();
                                }
                            },
                        ))
                        .child(action_button(
                            "toggle-progress-btn",
                            "进度",
                            false,
                            || false,
                            move || store.toggle_progress(),
                        ))
                        .child(action_button(
                            "toggle-diff-panel-btn",
                            move || {
                                if show_diff.get() {
                                    "收起 Diff"
                                } else {
                                    "Diff"
                                }
                            },
                            false,
                            || false,
                            move || store.toggle_diff_panel(),
                        ))
                        .child(when(
                            move || store.read(|app| app.show_demo_controls),
                            move || {
                                action_button(
                                    "stream-sim-btn",
                                    "流式探针",
                                    false,
                                    || false,
                                    move || store.simulate_live_stream(),
                                )
                            },
                        )),
                ),
        )
        .child(thread_inline_waiting_strip(store))
        .child(progress_drawer(store))
        .child(
            view()
                .flex_1()
                .flex_row()
                .min_w(px(0.0))
                .child(lane_conversation_view(store))
                .child(when(
                    move || show_diff.get(),
                    move || diff_inspector_panel(store),
                )),
        )
}
