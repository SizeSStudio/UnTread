//! Quiet editorial thread workspace (Direction A v8 `renderThreadWorkbench`): the stream opens at
//! the latest message, live Markdown, collapsible tool traces opening Diff in the right-hand
//! `活页`, D26 native `<WebView>` HTML preview with OS-browser fallback, and the floating composer
//! whose bar carries attach, the agent / model picker, `进度` / `Diff`, and stop / send.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use nsh_core::{element::ScrollEvent, keymap::When, platform::Os, prelude::*};
use ut_client::app_state::format_clock;
use ut_client::app_state::{
    AGENT_PRESET_DEFAULT, AgentModelGroup, DesktopAppState, FailedUnsentMessage, FileKind,
    InspectorState, QueuedPromptItem, THINKING_DEFAULT, ThreadArtifactTab, agent_spec_label,
    agent_spec_value, thinking_label,
};
use ut_client::diff_parser::extract_html_paths;
use ut_client::store::OPTIMISTIC_ITEM_PREFIX;
use ut_protocol::api::types::{AgentSpec, ItemId, LaneId, OriginKind, RunId};
use ut_protocol::api::views::{
    ChildrenSummary, ItemKind, ItemStatus, RunStatus, TaskStatus, ThreadRelation, ThreadStatus,
    ThreadView, TimelineItem,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    composer::{ComposerCallbacks, chat_composer},
    controls::{
        ButtonTone, MenuOption, action_button, chip_button, clickable_row, empty_state,
        focused_ime_input_field, icon_button, icon_label_button, ime_input_field, menu_select,
        pill_badge, quiet_button, status_dot,
    },
    icons::{Icon, icon},
    markdown::markdown_with_code_copy,
};
use crate::views::assist::{assist_buttons, assist_popovers, context_button, mention_chips};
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
    let open_file_test_id = format!("tool-open-file-{}", item_id.0);
    let file_chip_prefix = format!("tool-file-{}", item_id.0);
    // Paths the tool touched that exist here, each opening in `活页 · 产物与文件`.
    let local_files = computed(move || {
        let raws: Vec<String> = item.with(|i| {
            i.tool
                .as_ref()
                .map(|t| {
                    let mut v: Vec<String> = t.locations.iter().map(|l| l.path.clone()).collect();
                    if let Some(d) = &t.diff {
                        v.extend(d.files.iter().map(|f| f.path.clone()));
                    }
                    v
                })
                .unwrap_or_default()
        });
        store.read(|app| {
            let joined = raws.join(" ");
            let mut found = app.local_file_mentions(&joined, 8);
            // Bare names without an artifact extension still count when they resolve.
            for raw in &raws {
                if found.iter().all(|(r, _)| r != raw)
                    && let Some(abs) = app.resolve_local_file(raw)
                {
                    found.push((raw.clone(), abs));
                }
            }
            found.truncate(8);
            found
        })
    });
    let first_local = computed(move || local_files.with(|f| f.first().map(|(_, abs)| abs.clone())));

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
                .min_h(px(32.0))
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
                .child(when(
                    move || first_local.with(Option::is_some),
                    move || {
                        action_button(
                            &open_file_test_id,
                            "打开文件",
                            false,
                            || false,
                            move || {
                                if let Some(p) = first_local.get_untracked() {
                                    store.open_file_in_inspector(p);
                                }
                            },
                        )
                    },
                ))
                .child(action_button(
                    &toggle_test_id,
                    move || {
                        if is_expanded.get() {
                            SharedString::from("收起")
                        } else {
                            SharedString::from("详情")
                        }
                    },
                    false,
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
                let chip_prefix = file_chip_prefix.clone();

                view()
                    .p_4()
                    .gap_3()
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
                                    .unwrap_or("工具未提供输入摘要");
                                SharedString::from(format!("输入：{}", tidy_paths(input)))
                            })
                        })
                        .text_sm()
                        .line_height(px(22.0))
                        .text_color(ui::fg),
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
                        move || local_files.with(|f| !f.is_empty()),
                        move || {
                            let prefix = chip_prefix.clone();
                            view().flex_row().flex_wrap().gap_1p5().child(each(
                                local_files,
                                |(raw, _): &(String, String)| raw.clone(),
                                move |pair, idx| {
                                    let (raw, abs) = pair.get_untracked();
                                    chip_button(
                                        &format!("{prefix}-{}", idx.get_untracked()),
                                        tidy_paths(&raw),
                                        || false,
                                        move || store.open_file_in_inspector(abs.clone()),
                                    )
                                },
                            ))
                        },
                    ))
                    .child(when(
                        move || has_diff,
                        move || {
                            let target = first_file.clone();
                            action_button(
                                &diff_btn_id,
                                "查看代码变更",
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
                            move || {
                                let target = store
                                    .read_untracked(|app| app.resolve_local_file(&path_preview))
                                    .unwrap_or_else(|| path_preview.clone());
                                store.open_html_artifact_inspector(target);
                            },
                        ))
                        .child(quiet_button(
                            &browser_btn_id,
                            "外部浏览器",
                            || false,
                            || false,
                            move || {
                                let target = store
                                    .read_untracked(|app| app.resolve_local_file(&path_browser))
                                    .unwrap_or_else(|| path_browser.clone());
                                store.open_html_in_browser(target);
                            },
                        ))
                },
            ))
        },
    )
}

/// Compact chip label for a local artifact mentioned in a message: basename by default, adding the
/// parent folder name only when two chips in the same message share a basename.
fn compact_artifact_label(abs: &str, all_abs: &[String]) -> String {
    let p = std::path::Path::new(abs);
    let name = p
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(abs);
    let duplicate = all_abs
        .iter()
        .filter(|other| {
            std::path::Path::new(other.as_str())
                .file_name()
                .and_then(|s| s.to_str())
                == Some(name)
        })
        .count()
        > 1;
    if duplicate
        && let Some(parent) = p
            .parent()
            .and_then(|d| d.file_name())
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
    {
        return format!("{parent}/{name}");
    }
    name.to_owned()
}

/// Keeps only non-code deliverable artifacts (HTML, Markdown, images, PDF, etc.) as message chips,
/// consistent with `产物与文件`'s default code filter. Code links inside Markdown remain clickable.
fn message_artifact_chips(app: &DesktopAppState, body: &str) -> Vec<(String, String)> {
    let items: Vec<(String, String)> = app
        .local_file_mentions(body, 6)
        .into_iter()
        .filter(|(_, abs)| !FileKind::of(std::path::Path::new(abs)).is_code())
        .collect();
    let all_abs: Vec<String> = items.iter().map(|(_, abs)| abs.clone()).collect();
    items
        .into_iter()
        .map(|(_, abs)| {
            let badge = FileKind::of(std::path::Path::new(&abs)).badge();
            let short = compact_artifact_label(&abs, &all_abs);
            (format!("{badge} · {short}"), abs)
        })
        .collect()
}

// `User` means an input, not necessarily one authored by the owner.
fn owner_input(item: &TimelineItem) -> bool {
    item.kind == ItemKind::User
        && item
            .origin
            .as_ref()
            .is_some_and(|o| o.kind == OriginKind::Owner)
}

fn input_source(item: &TimelineItem) -> String {
    let Some(origin) = &item.origin else {
        return "来源未知".to_owned();
    };
    let kind = match origin.kind {
        OriginKind::Owner => return "我".to_owned(),
        OriginKind::Job => "定时任务",
        OriginKind::System => "系统",
        OriginKind::Other => "他人",
    };
    let label = origin.label.trim();
    if label.is_empty() {
        kind.to_owned()
    } else {
        format!("{kind} · {label}")
    }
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
            ItemKind::User => SharedString::from(input_source(i)),
            ItemKind::Assistant => {
                if let Some(author) = &i.author {
                    SharedString::from(format!("助手 · {}", author.agent))
                } else {
                    SharedString::from("助手")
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
        let linked_lane = item.with_untracked(|i| i.linked_lane.clone());
        if let Some(child_lane) = linked_lane {
            let raw_item_id = item.get_untracked().id.0;
            let banner_id = format!("delegate-return-{raw_item_id}");
            let open_id = format!("delegate-return-open-{raw_item_id}");
            let split_id = format!("delegate-return-split-{raw_item_id}");
            let child_for_open = child_lane.clone();
            let child_for_split = child_lane;
            let clock = move || {
                let offset = store.read(|app| app.timeline_utc_offset_minutes);
                item.with(|i| SharedString::from(format_clock(i.ts, offset)))
            };
            return view()
                .test_id(&banner_id)
                .w_full()
                .px_3p5()
                .py_2p5()
                .gap_1p5()
                .rounded(px(10.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1p5()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(status_dot(move || {
                                    item.with(|i| match i.linked_status.as_deref() {
                                        Some("done") => ui::status_online_color(),
                                        Some("waiting") => ui::status_pending_color(),
                                        Some("failed" | "interrupted") => ui::status_danger_color(),
                                        _ => ui::muted_fg(),
                                    })
                                }))
                                .child(
                                    text(header_label)
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ui::muted_fg),
                                )
                                .child(text(clock).text_xs().text_color(ui::muted_fg)),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(quiet_button(
                                    &split_id,
                                    "分屏",
                                    || false,
                                    || false,
                                    move || store.open_in_secondary_pane(child_for_split.clone()),
                                ))
                                .child(quiet_button(
                                    &open_id,
                                    "进入会话 →",
                                    || false,
                                    || false,
                                    move || store.select_thread(child_for_open.clone()),
                                )),
                        ),
                )
                .child(when(
                    move || item.with(|i| i.text.as_ref().is_some_and(|t| !t.is_empty())),
                    move || {
                        text(move || {
                            item.with(|i| SharedString::from(i.text.clone().unwrap_or_default()))
                        })
                        .text_sm()
                        .line_height(px(20.0))
                        .text_color(ui::fg)
                    },
                ))
                .into_element();
        }
        let mine = item.with_untracked(owner_input);
        let raw_item_id = item.get_untracked().id.0;
        let prefix = if mine { "user-msg" } else { "source-msg" };
        let msg_id = format!("{prefix}-{raw_item_id}");
        let file_prefix = if mine { "user-file" } else { "source-file" };
        let user_file_prefix = format!("{file_prefix}-{raw_item_id}");
        let user_copy_id = format!("user-copy-{raw_item_id}");
        let user_reuse_id = format!("user-reuse-{raw_item_id}");
        let user_has_text =
            move || item.with(|i| i.text.as_ref().is_some_and(|t| !t.trim().is_empty()));
        let user_files = computed(move || {
            let body = item.with(|i| i.text.clone().unwrap_or_default());
            store.read(|app| message_artifact_chips(app, &body))
        });
        let sending = move || mine && item.with(|i| i.id.0.starts_with(OPTIMISTIC_ITEM_PREFIX));
        let failed = move || item.with(|i| i.status == ItemStatus::Failed);
        let clock = move || {
            let offset = store.read(|app| app.timeline_utc_offset_minutes);
            item.with(|i| SharedString::from(format_clock(i.ts, offset)))
        };
        return view()
            .w_full()
            .style_when(mine, |s| s.items_end())
            .style_when(!mine, |s| s.items_start())
            .gap_1()
            .child(
                view()
                    .test_id(&msg_id)
                    .max_w(px(620.0))
                    .px_4()
                    .py_2p5()
                    .gap_1p5()
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(ui::border_color)
                    .bg(if mine {
                        ui::status_pending_soft
                    } else {
                        ui::card_bg
                    })
                    .child(when(
                        move || !mine,
                        move || {
                            text(header_label)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::muted_fg)
                        },
                    ))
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
                        move || user_files.with(|f| !f.is_empty()),
                        move || {
                            let prefix = user_file_prefix.clone();
                            view().flex_row().flex_wrap().gap_1p5().child(each(
                                user_files,
                                |(_, abs): &(String, String)| abs.clone(),
                                move |pair, idx| {
                                    let (label, abs) = pair.get_untracked();
                                    chip_button(
                                        &format!("{prefix}-{}", idx.get_untracked()),
                                        label,
                                        || false,
                                        move || store.open_file_in_inspector(abs.clone()),
                                    )
                                },
                            ))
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
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .pr_1()
                    .child(when(
                        move || mine && user_has_text(),
                        move || {
                            let copy_tid = user_copy_id.clone();
                            let reuse_tid = user_reuse_id.clone();
                            view()
                                .flex_row()
                                .items_center()
                                .gap_0p5()
                                .child(quiet_button(
                                    &copy_tid,
                                    "复制",
                                    || false,
                                    || false,
                                    move || {
                                        let body = item
                                            .with_untracked(|i| i.text.clone().unwrap_or_default());
                                        store.copy_text(body, "提示词");
                                    },
                                ))
                                .child(quiet_button(
                                    &reuse_tid,
                                    "复用",
                                    || false,
                                    move || store.read(|app| app.is_unpaired()),
                                    move || {
                                        let body = item
                                            .with_untracked(|i| i.text.clone().unwrap_or_default());
                                        store.reuse_prompt_into_composer(body);
                                    },
                                ))
                        },
                    ))
                    .child(when(sending, || {
                        text("发送中…").text_xs().text_color(ui::muted_fg)
                    }))
                    .child(when(failed, || {
                        text("未送达").text_xs().text_color(ui::status_danger_color)
                    }))
                    .child(text(clock).text_xs().text_color(ui::muted_fg)),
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
                view()
                    .test_id(&toggle_id)
                    .role(AccessibilityRole::Button)
                    .label("展开或收起思考过程")
                    .min_h(px(32.0))
                    .on_press(move || open.update(|o| *o = !*o))
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(when(
                        move || open.get(),
                        || icon(Icon::ChevronDown, 11.0, ui::muted_fg),
                    ))
                    .child(when(
                        move || !open.get(),
                        || icon(Icon::ChevronRight, 11.0, ui::muted_fg),
                    ))
                    .child(when(
                        move || item.with(|i| i.status == ItemStatus::Streaming),
                        || status_dot(ui::status_online_color),
                    ))
                    .child(
                        text(move || {
                            if item.with(|i| i.status == ItemStatus::Streaming) {
                                SharedString::from("思考中…")
                            } else {
                                SharedString::from("思考过程")
                            }
                        })
                        .text_xs()
                        .text_color(ui::muted_fg),
                    ),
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

    let item_key = item.get_untracked().id.0.clone();
    let copy_id = format!("msg-copy-{item_key}");
    let file_prefix = format!("msg-file-{item_key}");
    let has_text = move || item.with(|i| i.text.as_ref().is_some_and(|t| !t.is_empty()));
    // Non-code deliverable artifacts named in the reply: compact chips open them in the `活页`.
    let named_files = computed(move || {
        let body = item.with(|i| i.text.clone().unwrap_or_default());
        store.read(|app| message_artifact_chips(app, &body))
    });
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
                }))
                .child(view().flex_1())
                .child(when(
                    move || has_text() && kind == ItemKind::Assistant,
                    move || {
                        quiet_button(
                            &copy_id,
                            "复制",
                            || false,
                            || false,
                            move || {
                                let body =
                                    item.with_untracked(|i| i.text.clone().unwrap_or_default());
                                store.copy_text(body, "消息");
                            },
                        )
                    },
                )),
        )
        .child(when(has_tool, move || tool_call_section(store, item)))
        .child(when(has_text, move || {
            markdown_with_code_copy(
                item_key.clone(),
                move || item.with(|i| i.text.clone().unwrap_or_default()),
                is_streaming,
                move |code: String| store.copy_text(code, "代码"),
            )
        }))
        .child(when(
            move || named_files.with(|f| !f.is_empty()),
            move || {
                let prefix = file_prefix.clone();
                view().flex_row().flex_wrap().gap_1p5().child(each(
                    named_files,
                    |(_, abs): &(String, String)| abs.clone(),
                    move |pair, idx| {
                        let (label, abs) = pair.get_untracked();
                        chip_button(
                            &format!("{prefix}-{}", idx.get_untracked()),
                            label,
                            || false,
                            move || store.open_file_in_inspector(abs.clone()),
                        )
                    },
                ))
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

/// Distance from the bottom (pt) within which the stream counts as "at the latest message".
const NEAR_BOTTOM_PT: f32 = 96.0;

/// Model picker rows: the role default, then each agent's models (live from the node's probe, or
/// the built-in list until it reports), plus the thread's current choice when the list lacks it.
fn agent_menu_options(app: &DesktopAppState) -> Vec<MenuOption> {
    let requested = app.active_thread_agent_override();
    let current = requested.as_ref();
    let runs = app.session.store.runs_for_lane(&app.active_lane);
    let confirmed = runs.iter().find(|r| r.effective_agent.is_some());
    let status = runs
        .first()
        .and_then(|r| r.effective_agent_status.as_deref());
    let report = confirmed
        .and_then(|r| r.effective_agent.as_ref())
        .map(compact_agent_spec_label)
        .unwrap_or_else(|| "暂无回报".to_owned());
    let heading = match status {
        Some("rejected") => "上次切换被拒 · 最近确认",
        Some("pending") => "等待确认 · 最近确认",
        _ => "ACP 最近确认",
    };
    let mut info = MenuOption::new("__acp_report", report).group(heading);
    info.disabled = true;
    let request = current
        .map(|spec| agent_spec_label(Some(spec)))
        .unwrap_or_else(|| "跟随角色".to_owned());
    let mut next = MenuOption::new("__next_request", request).group("下次请求");
    next.disabled = true;
    let mut options = vec![
        info,
        next,
        MenuOption::new(AGENT_PRESET_DEFAULT, "默认（跟随角色）").group("候选模型"),
    ];
    let catalog = app.model_catalog();
    for g in &catalog {
        let group = if g.reported {
            format!("{} · 节点已上报", g.label)
        } else {
            format!("{} · 未验证候选", g.label)
        };
        options.push(
            MenuOption::new(g.agent.0.clone(), format!("{} · 默认模型", g.agent.0))
                .group(group.clone()),
        );
        for m in &g.models {
            let label = if g.reported {
                m.label.clone()
            } else {
                format!("{} · 未验证", m.label)
            };
            options.push(MenuOption::new(m.value(), label).group(group.clone()));
        }
    }
    let value = agent_spec_value(current);
    if !options.iter().any(|o| o.value == value) {
        options.push(MenuOption::new(value, agent_spec_label(current)).group("当前"));
    }
    options
}

/// The model pill separates the next request from the last ACP-confirmed configuration.
fn model_pill_label(
    catalog: &[AgentModelGroup],
    current: Option<&AgentSpec>,
    effective: Option<&AgentSpec>,
) -> String {
    let Some(spec) = current else {
        return effective
            .map(|spec| format!("默认请求 · 上次 {}", compact_agent_spec_label(spec)))
            .unwrap_or_else(|| "默认请求".to_owned());
    };
    match spec.model.as_deref().filter(|m| !m.trim().is_empty()) {
        Some(model) => catalog
            .iter()
            .find(|g| g.agent == spec.agent)
            .and_then(|g| {
                g.models
                    .iter()
                    .find(|m| m.model == model)
                    .map(|m| (m.label.clone(), g.reported))
            })
            .map_or_else(
                || format!("{} · {model}", spec.agent.0),
                |(label, reported)| {
                    if reported {
                        label
                    } else {
                        format!("{label} · 未验证")
                    }
                },
            ),
        None => format!("{} · 默认模型", spec.agent.0),
    }
}

fn compact_agent_spec_label(spec: &AgentSpec) -> String {
    let model = spec
        .model
        .as_deref()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or("模型未回报");
    let mut label = format!("{} · {model}", spec.agent.0);
    if let Some(thinking) = spec.thinking.as_deref().filter(|v| !v.trim().is_empty()) {
        label.push_str(&format!(" · 思考{}", thinking_label(thinking)));
    }
    label
}

/// Thinking picker rows: the agent's default, then the levels the chosen model takes.
fn thinking_menu_options(levels: &[String], current: Option<&str>) -> Vec<MenuOption> {
    let mut options = vec![MenuOption::new(THINKING_DEFAULT, "思考 · 默认")];
    for l in levels {
        if l.eq_ignore_ascii_case(THINKING_DEFAULT) {
            continue;
        }
        options.push(MenuOption::new(
            l.clone(),
            format!("思考 · {}", thinking_label(l)),
        ));
    }
    if let Some(c) = current
        && !c.eq_ignore_ascii_case(THINKING_DEFAULT)
        && !levels.iter().any(|l| l == c)
    {
        options.push(MenuOption::new(c, format!("思考 · {}", thinking_label(c))));
    }
    options
}

/// Collapsible model / thinking / context strip shown above the capsule on narrow/mobile screens.
fn composer_compact_options_tray(store: AppStore, options_open: Signal<bool>) -> impl IntoElement {
    when(
        move || options_open.get(),
        move || {
            view()
                .test_id("composer-options-tray")
                .w_full()
                .max_w(px(800.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1p5()
                .rounded(px(10.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(context_button(store))
                .child(menu_select(
                    "composer-agent-select",
                    "本线程的模型",
                    move || {
                        store.read(|app| {
                            SharedString::from(model_pill_label(
                                &app.model_catalog(),
                                app.active_thread_agent_override().as_ref(),
                                app.effective_active_agent().as_ref(),
                            ))
                        })
                    },
                    132.0,
                    move || store.read(agent_menu_options),
                    move || {
                        store.read(|app| {
                            Some(agent_spec_value(
                                app.active_thread_agent_override().as_ref(),
                            ))
                        })
                    },
                    move || store.read(|app| app.is_unpaired() || app.active_thread().is_none()),
                    move |v: &str| store.set_active_thread_model_value(v),
                ))
                .child(menu_select(
                    "composer-thinking-select",
                    "本线程的思考强度",
                    move || {
                        store.read(|app| {
                            SharedString::from(
                                match app.active_thread_agent_override().and_then(|s| s.thinking) {
                                    Some(t) => format!("思考 · {}", thinking_label(&t)),
                                    None => "思考 · 默认".to_owned(),
                                },
                            )
                        })
                    },
                    84.0,
                    move || {
                        store.read(|app| {
                            thinking_menu_options(
                                &app.active_thread_thinking_levels(),
                                app.active_thread_agent_override()
                                    .and_then(|s| s.thinking)
                                    .as_deref(),
                            )
                        })
                    },
                    move || {
                        store.read(|app| {
                            Some(
                                app.active_thread_agent_override()
                                    .and_then(|s| s.thinking)
                                    .unwrap_or_else(|| THINKING_DEFAULT.to_owned()),
                            )
                        })
                    },
                    move || store.read(|app| app.is_unpaired() || app.active_thread().is_none()),
                    move |v: &str| store.set_active_thread_thinking(v),
                ))
                .child(when(
                    move || store.read(|app| app.can_resume_active_thread()),
                    move || {
                        icon_label_button(
                            "resume-run-btn",
                            Icon::Play,
                            "继续本轮",
                            "",
                            ButtonTone::Quiet,
                            || false,
                            move || store.read(|app| app.is_unpaired()),
                            move || store.resume_active_run(),
                        )
                    },
                ))
        },
    )
}

/// Bottom bar, left: adapts cleanly from wide desktop (full single row), narrow/split desktop
/// (compact icons on one row, never wrapping into a tall tower), to mobile (attach, `/`, `@`, and
/// a collapsible `模型` toggle).
fn composer_left_bar(
    store: AppStore,
    composer_width: Signal<f32>,
    options_open: Signal<bool>,
) -> impl IntoElement {
    let files_open = computed(move || {
        store.read(|app| {
            matches!(
                app.inspector,
                Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Files))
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
    let diff_open = computed(move || {
        store.read(|app| {
            matches!(
                app.inspector,
                Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Diff))
            )
        })
    });
    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    let compact_mode = computed(move || is_mobile || composer_width.get() < 460.0);
    let tight_desktop = computed(move || !compact_mode.get() && composer_width.get() < 680.0);
    let unpaired = move || store.read(|app| app.is_unpaired());

    view()
        .flex_row()
        .items_center()
        .gap_1()
        .flex_1()
        .min_w(px(0.0))
        .child(icon_button(
            "composer-attach-btn",
            Icon::Clip,
            "添加文件，或 ⌘V 粘贴截图",
            || false,
            unpaired,
            move || store.pick_attachments(),
        ))
        .child(assist_buttons(store))
        .child(when(
            move || compact_mode.get(),
            move || {
                quiet_button(
                    "composer-options-toggle",
                    move || {
                        if options_open.get() {
                            SharedString::from("收起")
                        } else {
                            SharedString::from("模型")
                        }
                    },
                    move || options_open.get(),
                    || false,
                    move || options_open.update(|v| *v = !*v),
                )
            },
        ))
        .child(when(
            move || !compact_mode.get(),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .min_w(px(0.0))
                    .child(context_button(store))
                    .child(menu_select(
                        "composer-agent-select",
                        "本线程的模型",
                        move || {
                            store.read(|app| {
                                SharedString::from(model_pill_label(
                                    &app.model_catalog(),
                                    app.active_thread_agent_override().as_ref(),
                                    app.effective_active_agent().as_ref(),
                                ))
                            })
                        },
                        114.0,
                        move || store.read(agent_menu_options),
                        move || {
                            store.read(|app| {
                                Some(agent_spec_value(
                                    app.active_thread_agent_override().as_ref(),
                                ))
                            })
                        },
                        move || {
                            store.read(|app| app.is_unpaired() || app.active_thread().is_none())
                        },
                        move |v: &str| store.set_active_thread_model_value(v),
                    ))
                    .child(menu_select(
                        "composer-thinking-select",
                        "本线程的思考强度",
                        move || {
                            store.read(|app| {
                                SharedString::from(
                                    match app
                                        .active_thread_agent_override()
                                        .and_then(|s| s.thinking)
                                    {
                                        Some(t) => format!("思考 · {}", thinking_label(&t)),
                                        None => "思考 · 默认".to_owned(),
                                    },
                                )
                            })
                        },
                        74.0,
                        move || {
                            store.read(|app| {
                                thinking_menu_options(
                                    &app.active_thread_thinking_levels(),
                                    app.active_thread_agent_override()
                                        .and_then(|s| s.thinking)
                                        .as_deref(),
                                )
                            })
                        },
                        move || {
                            store.read(|app| {
                                Some(
                                    app.active_thread_agent_override()
                                        .and_then(|s| s.thinking)
                                        .unwrap_or_else(|| THINKING_DEFAULT.to_owned()),
                                )
                            })
                        },
                        move || {
                            store.read(|app| app.is_unpaired() || app.active_thread().is_none())
                        },
                        move |v: &str| store.set_active_thread_thinking(v),
                    ))
                    .child(view().w(px(1.0)).h(px(14.0)).mx_0p5().bg(ui::border_color))
                    .child(when(
                        move || tight_desktop.get(),
                        move || {
                            view()
                                .flex_row()
                                .items_center()
                                .gap_0p5()
                                .child(icon_button(
                                    "toggle-files-panel-btn",
                                    Icon::Folder,
                                    "产物与文件（⌘\\）",
                                    move || files_open.get(),
                                    || false,
                                    move || store.toggle_files_panel(),
                                ))
                                .child(icon_button(
                                    "toggle-progress-btn",
                                    Icon::Pulse,
                                    "协作与进度",
                                    move || progress_open.get(),
                                    || false,
                                    move || store.toggle_progress(),
                                ))
                                .child(icon_button(
                                    "toggle-diff-panel-btn",
                                    Icon::Panel,
                                    "变更 Diff",
                                    move || diff_open.get(),
                                    || false,
                                    move || store.toggle_diff_panel(),
                                ))
                        },
                    ))
                    .child(when(
                        move || !tight_desktop.get(),
                        move || {
                            view()
                                .flex_row()
                                .items_center()
                                .gap_0p5()
                                .child(icon_label_button(
                                    "toggle-files-panel-btn",
                                    Icon::Folder,
                                    "产物",
                                    "在右侧活页查看本线程产物与文件（⌘\\）",
                                    ButtonTone::Quiet,
                                    move || files_open.get(),
                                    || false,
                                    move || store.toggle_files_panel(),
                                ))
                                .child(icon_label_button(
                                    "toggle-progress-btn",
                                    Icon::Pulse,
                                    "协作",
                                    "查看项目线程与当前进度",
                                    ButtonTone::Quiet,
                                    move || progress_open.get(),
                                    || false,
                                    move || store.toggle_progress(),
                                ))
                                .child(icon_label_button(
                                    "toggle-diff-panel-btn",
                                    Icon::Panel,
                                    "Diff",
                                    "",
                                    ButtonTone::Quiet,
                                    move || diff_open.get(),
                                    || false,
                                    move || store.toggle_diff_panel(),
                                ))
                        },
                    ))
                    .child(when(
                        move || store.read(|app| app.can_resume_active_thread()),
                        move || {
                            icon_label_button(
                                "resume-run-btn",
                                Icon::Play,
                                "继续本轮",
                                "",
                                ButtonTone::Quiet,
                                || false,
                                move || store.read(|app| app.is_unpaired()),
                                move || store.resume_active_run(),
                            )
                        },
                    ))
            },
        ))
}

/// Bottom bar, right: `停止` + `排队` + `插话` while a turn runs, else `发送`.
fn composer_right_bar(store: AppStore, is_running: Memo<bool>) -> impl IntoElement {
    let can_submit = computed(move || {
        store.read_composer(|app| app.can_send_active_lane() && app.composer_can_submit())
    });
    view()
        .flex_row()
        .items_center()
        .gap_1p5()
        .child(when(
            move || is_running.get(),
            move || {
                icon_label_button(
                    "stop-run-btn",
                    Icon::Stop,
                    "停止",
                    "停止本轮",
                    ButtonTone::Danger,
                    || false,
                    move || store.read(|app| app.is_unpaired()),
                    move || store.stop_active_run(),
                )
            },
        ))
        .child(when(
            move || {
                is_running.get() && store.read_composer(|app| app.assist_submit_label().is_none())
            },
            move || {
                quiet_button(
                    "composer-queue-btn",
                    "排队",
                    || false,
                    move || !can_submit.get(),
                    move || store.enqueue_composer_prompt(),
                )
            },
        ))
        .child(icon_label_button(
            "composer-send",
            Icon::Send,
            move || {
                let send = if is_running.get() { "插话" } else { "发送" };
                SharedString::from(
                    store
                        .read_composer(DesktopAppState::assist_submit_label)
                        .unwrap_or(send),
                )
            },
            store.read_untracked(|app| app.preferences.send_shortcut.hint()),
            ButtonTone::Primary,
            || false,
            move || !can_submit.get(),
            move || store.submit_or_confirm(),
        ))
}

/// Compact per-lane prompt queue strip rendered directly above the composer capsule when the user
/// queues follow-up turns behind a running turn (Mira Ch. 07 `Queues and steering`).
fn prompt_queue_strip(store: AppStore, is_running: Memo<bool>) -> impl IntoElement {
    let queue_items = computed(move || {
        store.read(|app| {
            app.active_prompt_queue()
                .map(|q| q.items.clone())
                .unwrap_or_default()
        })
    });
    let queue_paused =
        computed(move || store.read(|app| app.active_prompt_queue().is_some_and(|q| q.paused)));
    let pause_reason = computed(move || {
        store.read(|app| {
            app.active_prompt_queue()
                .and_then(|q| q.pause_reason.clone())
                .unwrap_or_else(|| "队列已暂停".to_owned())
        })
    });

    when(
        move || queue_items.with(|list| !list.is_empty()),
        move || {
            view()
                .test_id("prompt-queue-strip")
                .w_full()
                .max_w(px(800.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(move || {
                    if queue_paused.get() {
                        ui::status_pending_color()
                    } else {
                        ui::border_color()
                    }
                })
                .bg(ui::card_bg)
                .px_3()
                .py_2()
                .gap_1p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1p5()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(when(
                                    move || queue_paused.get(),
                                    || status_dot(ui::status_pending_color),
                                ))
                                .child(
                                    text(move || {
                                        let count = queue_items.with(Vec::len);
                                        if queue_paused.get() {
                                            SharedString::from(format!(
                                                "待发队列（{count}）· {}",
                                                pause_reason.get()
                                            ))
                                        } else {
                                            SharedString::from(format!(
                                                "待发队列 · {count} 条（本轮结束后顺序发送）"
                                            ))
                                        }
                                    })
                                    .test_id("prompt-queue-header")
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .number_of_lines(1)
                                    .text_color(move || {
                                        if queue_paused.get() {
                                            ui::status_pending_color()
                                        } else {
                                            ui::muted_fg()
                                        }
                                    }),
                                ),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .flex_shrink_0()
                                .child(when(
                                    move || queue_paused.get(),
                                    move || {
                                        action_button(
                                            "queue-resume-btn",
                                            "继续发送",
                                            true,
                                            move || store.read(|app| app.is_unpaired()),
                                            move || {
                                                let lane = store
                                                    .read_untracked(|app| app.active_lane.clone());
                                                store.resume_prompt_queue(lane);
                                            },
                                        )
                                    },
                                ))
                                .child(quiet_button(
                                    "queue-clear-btn",
                                    "清空",
                                    || false,
                                    || false,
                                    move || {
                                        let lane =
                                            store.read_untracked(|app| app.active_lane.clone());
                                        store.clear_prompt_queue(lane);
                                    },
                                )),
                        ),
                )
                .child(each(
                    queue_items,
                    |it: &QueuedPromptItem| it.id.0.clone(),
                    move |item_sig, idx| {
                        let item_id = item_sig.get_untracked().id;
                        let item_id_steer = item_id.clone();
                        let item_id_stop = item_id.clone();
                        let item_id_up = item_id.clone();
                        let item_id_recall = item_id.clone();
                        let item_id_remove = item_id.clone();
                        let raw_id = item_id.0.clone();
                        let row_tid = format!("queue-item-{raw_id}");
                        let steer_tid = format!("queue-steer-{raw_id}");
                        let stop_run_tid = format!("queue-stop-run-{raw_id}");
                        let up_tid = format!("queue-up-{raw_id}");
                        let recall_tid = format!("queue-recall-{raw_id}");
                        let remove_tid = format!("queue-remove-{raw_id}");
                        view()
                            .test_id(&row_tid)
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded(px(6.0))
                            .bg(ui::surface_bg)
                            .border_1()
                            .border_color(ui::border_color)
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(
                                        text(move || {
                                            SharedString::from(format!("#{}", idx.get() + 1))
                                        })
                                        .flex_shrink_0()
                                        .text_xs()
                                        .font_family("ui-monospace")
                                        .text_color(ui::muted_fg),
                                    )
                                    .child(
                                        text(move || {
                                            item_sig.with(|it| {
                                                let line =
                                                    it.text.lines().next().unwrap_or("").trim();
                                                if line.is_empty() && it.attachments_count > 0 {
                                                    SharedString::from(format!(
                                                        "附件 {} 个",
                                                        it.attachments_count
                                                    ))
                                                } else {
                                                    SharedString::from(line.to_owned())
                                                }
                                            })
                                        })
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .number_of_lines(1)
                                        .text_xs()
                                        .text_color(ui::fg),
                                    )
                                    .child(when(
                                        move || item_sig.with(|it| it.attachments_count > 0),
                                        move || {
                                            pill_badge(
                                                move || {
                                                    item_sig.with(|it| {
                                                        SharedString::from(format!(
                                                            "附件 {}",
                                                            it.attachments_count
                                                        ))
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
                                    .gap_0p5()
                                    .flex_shrink_0()
                                    .child(when(
                                        move || is_running.get(),
                                        move || {
                                            let steer_id = steer_tid.clone();
                                            let stop_id = stop_run_tid.clone();
                                            let id_for_steer = item_id_steer.clone();
                                            let id_for_stop = item_id_stop.clone();
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .gap_0p5()
                                                .child(quiet_button(
                                                    &steer_id,
                                                    "插话",
                                                    || false,
                                                    || false,
                                                    move || {
                                                        let lane = store.read_untracked(|app| {
                                                            app.active_lane.clone()
                                                        });
                                                        store.steer_queued_prompt(
                                                            lane,
                                                            id_for_steer.clone(),
                                                        );
                                                    },
                                                ))
                                                .child(quiet_button(
                                                    &stop_id,
                                                    "停并运行",
                                                    || false,
                                                    || false,
                                                    move || {
                                                        let lane = store.read_untracked(|app| {
                                                            app.active_lane.clone()
                                                        });
                                                        store.stop_and_run_queued_prompt(
                                                            lane,
                                                            id_for_stop.clone(),
                                                        );
                                                    },
                                                ))
                                        },
                                    ))
                                    .child(when(
                                        move || idx.get() > 0,
                                        move || {
                                            let up_id = up_tid.clone();
                                            let id_for_up = item_id_up.clone();
                                            quiet_button(
                                                &up_id,
                                                "上移",
                                                || false,
                                                || false,
                                                move || {
                                                    let lane = store.read_untracked(|app| {
                                                        app.active_lane.clone()
                                                    });
                                                    store.move_queued_prompt(
                                                        lane,
                                                        id_for_up.clone(),
                                                        -1,
                                                    );
                                                },
                                            )
                                        },
                                    ))
                                    .child(quiet_button(
                                        &recall_tid,
                                        "撤回",
                                        || false,
                                        || false,
                                        move || {
                                            let lane =
                                                store.read_untracked(|app| app.active_lane.clone());
                                            store
                                                .recall_queued_prompt(lane, item_id_recall.clone());
                                        },
                                    ))
                                    .child(icon_button(
                                        &remove_tid,
                                        Icon::Close,
                                        "移出队列",
                                        || false,
                                        || false,
                                        move || {
                                            let lane =
                                                store.read_untracked(|app| app.active_lane.clone());
                                            store
                                                .remove_queued_prompt(lane, item_id_remove.clone());
                                        },
                                    )),
                            )
                    },
                ))
        },
    )
}

/// Live run elapsed / quiet status strip shown quietly above the composer while a turn runs.
fn run_activity_strip(store: AppStore, is_running: Memo<bool>) -> impl IntoElement {
    let clock_tick = signal(0_u64);
    set_interval(Duration::from_secs(1), move || {
        if is_running.get_untracked() {
            clock_tick.update(|n| *n = n.wrapping_add(1));
        }
    });
    let activity = computed(move || {
        let _ = clock_tick.get();
        if !is_running.get() {
            return None;
        }
        store.read(DesktopAppState::active_run_activity)
    });
    when(
        move || activity.with(Option::is_some),
        move || {
            view()
                .test_id("run-activity-strip")
                .w_full()
                .max_w(px(800.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2p5()
                .py_1()
                .rounded(px(8.0))
                .bg(ui::card_bg)
                .border_1()
                .border_color(ui::border_color)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(status_dot(move || {
                            if activity.get().is_some_and(|a| a.stalled) {
                                ui::status_pending_color()
                            } else {
                                ui::status_online_color()
                            }
                        }))
                        .child(
                            text(move || {
                                SharedString::from(
                                    activity.get().map(|a| a.label()).unwrap_or_default(),
                                )
                            })
                            .test_id("run-activity-label")
                            .text_xs()
                            .tabular_nums()
                            .text_color(move || {
                                if activity.get().is_some_and(|a| a.stalled) {
                                    ui::status_pending_color()
                                } else {
                                    ui::muted_fg()
                                }
                            }),
                        ),
                )
                .child(
                    text("Enter 插话 · ⌥↵ 加入待发队列")
                        .text_xs()
                        .text_color(ui::muted_fg),
                )
        },
    )
}

/// Top in-thread find bar (`⌘F`): search body + tool calls, step hits, or filter to matches only.
fn transcript_find_bar(store: AppStore) -> impl IntoElement {
    let open = computed(move || store.read(|app| app.transcript_find_open));
    let only_matches = computed(move || store.read(|app| app.transcript_find_only_matches));
    let status = computed(move || store.read(DesktopAppState::transcript_find_status_label));
    let has_hits = computed(move || store.read(|app| !app.transcript_find_hits().is_empty()));

    when(
        move || open.get(),
        move || {
            let find_ref = element_ref();
            let seen_tick = stored(store.transcript_find_focus_tick.get_untracked());
            effect(move || {
                let tick = store.transcript_find_focus_tick.get();
                let bumped = seen_tick.with(|seen| {
                    let changed = *seen != tick;
                    *seen = tick;
                    changed
                });
                if bumped {
                    nsh_core::element::after_render(move || find_ref.focus());
                }
            });
            view()
                .test_id("transcript-find-bar")
                .flex_row()
                .items_center()
                .gap_2()
                .px_4()
                .py_1p5()
                .bg(ui::card_bg)
                .border_b_1()
                .border_color(ui::border_color)
                .child(focused_ime_input_field(
                    "transcript-find-input",
                    "查找当前对话正文与工具记录…",
                    find_ref,
                    || false,
                    move || store.read(|app| app.transcript_find_query.clone()),
                    move |v| store.set_transcript_find_query(v.to_owned()),
                    move |_| store.step_transcript_find(1),
                ))
                .child(when(
                    move || !status.get().is_empty(),
                    move || {
                        text(move || SharedString::from(status.get()))
                            .test_id("transcript-find-count")
                            .flex_shrink_0()
                            .text_xs()
                            .tabular_nums()
                            .text_color(move || {
                                if has_hits.get() {
                                    ui::fg()
                                } else {
                                    ui::status_danger_color()
                                }
                            })
                    },
                ))
                .child(quiet_button(
                    "transcript-find-prev",
                    "上一个",
                    || false,
                    move || !has_hits.get(),
                    move || store.step_transcript_find(-1),
                ))
                .child(quiet_button(
                    "transcript-find-next",
                    "下一个",
                    || false,
                    move || !has_hits.get(),
                    move || store.step_transcript_find(1),
                ))
                .child(quiet_button(
                    "transcript-find-filter-btn",
                    "仅看匹配",
                    move || only_matches.get(),
                    || false,
                    move || store.toggle_transcript_find_only_matches(),
                ))
                .child(icon_button(
                    "transcript-find-close",
                    Icon::Close,
                    "关闭查找（Esc）",
                    || false,
                    || false,
                    move || store.close_transcript_find(),
                ))
        },
    )
}

/// Shared centered editorial timeline + composer area rendered for both `主对话` and project threads.
///
/// The stream opens at the latest message and follows new output while the reader is near the
/// bottom; scrolled up, it stays put and a quiet `↓ 回到最新` pill brings it back.
pub(crate) fn lane_conversation_view(store: AppStore) -> impl IntoElement {
    let relation = relation_navigation(store);
    let items = computed(move || {
        store.read(|app| {
            let queued_ids: HashSet<String> = app
                .session
                .store
                .queued_inputs_for_lane(&app.active_lane)
                .into_iter()
                .map(|i| format!("in:{}", i.id.0))
                .collect();
            let visible = |it: &&TimelineItem| {
                !(it.kind == ItemKind::User
                    && (it.status == ItemStatus::Cancelled || queued_ids.contains(&it.id.0)))
            };
            let all = app.session.store.items_for_lane(&app.active_lane);
            if app.transcript_find_open
                && app.transcript_find_only_matches
                && !app.transcript_find_query.trim().is_empty()
            {
                let hits: HashSet<ItemId> = app
                    .transcript_find_hits()
                    .into_iter()
                    .map(|h| h.item_id)
                    .collect();
                all.iter()
                    .filter(visible)
                    .filter(|it| hits.contains(&it.id))
                    .cloned()
                    .collect::<Vec<_>>()
            } else {
                all.iter().filter(visible).cloned().collect::<Vec<_>>()
            }
        })
    });
    let find_hit_ids = computed(move || {
        store.read(|app| {
            if !app.transcript_find_open || app.transcript_find_query.trim().is_empty() {
                HashSet::new()
            } else {
                app.transcript_find_hits()
                    .into_iter()
                    .map(|h| h.item_id)
                    .collect()
            }
        })
    });
    let active_find_id = computed(move || store.read(DesktopAppState::active_transcript_find_item));
    let unsent_items =
        computed(move || store.read(|app| app.failed_unsent_for_lane(&app.active_lane).to_vec()));
    let is_running = computed(move || {
        store.read(|app| {
            app.active_thread()
                .is_some_and(|t| t.current_run.is_some() || t.status == ThreadStatus::Running)
        })
    });
    // Reading a stale `items` recomputes it synchronously and borrows the store again.
    // Finish each state read before resolving the visible anchors.
    let anchors = computed(move || {
        items.with(|list| {
            list.iter()
                .filter_map(|it| Some((it.run_id.clone()?, it.id.clone())))
                .collect::<HashMap<_, _>>()
        })
    });
    let spawned_after_item = computed(move || {
        let by_run = store.read(|app| {
            let mut by_run: HashMap<RunId, Vec<(i64, LaneId)>> = HashMap::new();
            for thread in app.session.store.threads.values() {
                if thread.relation == Some(ThreadRelation::Delegate)
                    && thread.parent_lane.as_ref() == Some(&app.active_lane)
                    && let Some(prun) = &thread.parent_run
                {
                    by_run
                        .entry(prun.clone())
                        .or_default()
                        .push((thread.created_at, thread.id.clone()));
                }
            }
            by_run
        });
        if by_run.is_empty() {
            return HashMap::new();
        }
        anchors.with(|last| {
            let mut out: HashMap<ItemId, Vec<LaneId>> = HashMap::new();
            for (rid, mut kids) in by_run {
                kids.sort();
                if let Some(item_id) = last.get(&rid) {
                    out.entry(item_id.clone())
                        .or_default()
                        .extend(kids.into_iter().map(|(_, lane)| lane));
                }
            }
            out
        })
    });
    let checkpoint_after_item = computed(move || {
        let runs = store.read(|app| {
            app.session
                .store
                .runs_for_lane(&app.active_lane)
                .into_iter()
                .filter(|r| {
                    matches!(
                        r.status,
                        RunStatus::Done
                            | RunStatus::Stopped
                            | RunStatus::Failed
                            | RunStatus::Interrupted
                    )
                })
                .map(|r| (r.id.clone(), r.snapshot_ref.is_some()))
                .collect::<Vec<_>>()
        });
        if runs.is_empty() {
            return HashMap::new();
        }
        anchors.with(|last| {
            runs.into_iter()
                .filter_map(|(rid, snap)| Some((last.get(&rid)?.clone(), (rid, snap))))
                .collect()
        })
    });

    // `⌥Enter` (`Alt+Enter`): enqueue follow-up prompt behind the running turn.
    on_key_with(
        "alt+enter",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| {
            let ok = store.read_untracked(|app| {
                app.assist_target() == ut_client::app_state::AssistTarget::Lane
                    && app.assist_submit_label().is_none()
                    && app.can_send_active_lane()
                    && app.composer_can_submit()
            });
            if ok {
                store.enqueue_composer_prompt();
            }
        },
    );

    let can_recall_up = computed(move || {
        store.composer_focused.get() && store.read_composer(|app| app.can_step_prompt_history(-1))
    });
    let can_recall_down = computed(move || {
        store.composer_focused.get() && store.read_composer(|app| app.can_step_prompt_history(1))
    });

    // ---- Auto-scroll: open at the bottom, follow while near it.
    let scroll_ref = element_ref();
    let input_ref = element_ref();
    let near_bottom = signal(true);
    let lane_key = computed(move || store.read(|app| app.active_lane.clone()));
    let tail_key = computed(move || {
        items.with(|list| {
            (
                list.len(),
                list.last()
                    .map(|i| i.text.as_ref().map_or(0, String::len))
                    .unwrap_or(0),
                unsent_items.with(Vec::len),
            )
        })
    });
    let seen_lane = stored(None::<LaneId>);
    let seen_submit = stored(store.composer_focus_tick.get_untracked());
    effect(move || {
        let lane = lane_key.get();
        let _ = tail_key.get();
        let submit = store.composer_focus_tick.get();
        let lane_changed = seen_lane.with(|seen| {
            let changed = seen.as_ref() != Some(&lane);
            *seen = Some(lane);
            changed
        });
        let submitted = seen_submit.with(|seen| {
            let changed = *seen != submit;
            *seen = submit;
            changed
        });
        if lane_changed || submitted {
            near_bottom.set(true);
        }
        if lane_changed || submitted || near_bottom.get_untracked() {
            // After this commit renders, so the ref names the mounted scroll view and the end
            // includes the new rows.
            nsh_core::element::after_render(move || {
                scroll_ref.scroll_to_end(false);
                let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
                if (lane_changed || submitted) && !is_mobile {
                    input_ref.focus();
                }
            });
        }
    });

    let callbacks = ComposerCallbacks {
        on_change: move |text: &str| store.set_composer_draft(text.to_owned()),
        on_composition: move |composing: bool, text: &str| {
            let owned = text.to_owned();
            store.mutate_composer(|app| {
                if !app.is_unpaired() {
                    app.composer.set_composition(composing, owned);
                }
            });
        },
        on_submit: move || store.submit_or_confirm(),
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

    let stream = scroll()
        .test_id("conversation-scroll")
        .element_ref(&scroll_ref)
        .flex_1()
        // 12 pt fade at the bottom where messages glide smoothly toward the frosted composer.
        .mask_linear(deg(0.0), ui::tokens::fade_edge_stops())
        .on_scroll(move |e: &ScrollEvent| {
            let gap = e.content_size.height.0 - (e.offset.y.0 + e.size.height.0);
            let near = gap <= NEAR_BOTTOM_PT;
            if near != near_bottom.get_untracked() {
                near_bottom.set(near);
            }
        })
        .child(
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
                        move || {
                            let filtered = store.read(|app| {
                                app.transcript_find_open
                                    && app.transcript_find_only_matches
                                    && !app.transcript_find_query.trim().is_empty()
                            });
                            if filtered {
                                empty_state("当前查找无匹配条目，可清空关键词或关闭「仅看匹配」。")
                            } else {
                                empty_state("这里会显示本线程的对话。在下方发一条消息开始。")
                            }
                        },
                    ))
                    .child(each(
                        items,
                        // An authoritative item can replace a preview with the same id.
                        |it: &TimelineItem| (it.id.0.clone(), owner_input(it)),
                        move |it, _| {
                            let id_match = it.get_untracked().id;
                            let id_active = id_match.clone();
                            let id_spawn = id_match.clone();
                            let id_checkpoint = id_match.clone();
                            let is_matched =
                                computed(move || find_hit_ids.with(|s| s.contains(&id_match)));
                            let is_active_hit = computed(move || {
                                active_find_id.with(|a| a.as_ref() == Some(&id_active))
                            });
                            let spawned_lanes = computed(move || {
                                spawned_after_item
                                    .with(|m| m.get(&id_spawn).cloned().unwrap_or_default())
                            });
                            let checkpoint_info = computed(move || {
                                checkpoint_after_item.with(|m| m.get(&id_checkpoint).cloned())
                            });
                            view()
                                .gap_2()
                                .style_when(
                                    move || is_matched.get(),
                                    |s| {
                                        s.px_2p5()
                                            .py_1p5()
                                            .rounded(px(10.0))
                                            .border_1()
                                            .border_color(move || {
                                                if is_active_hit.get() {
                                                    ui::fg()
                                                } else {
                                                    ui::status_pending_color()
                                                }
                                            })
                                    },
                                )
                                .child(when(
                                    move || is_active_hit.get(),
                                    || {
                                        view()
                                            .test_id("transcript-active-match-badge")
                                            .flex_row()
                                            .justify_end()
                                            .pb_1()
                                            .child(pill_badge("当前匹配", true))
                                    },
                                ))
                                .child(timeline_item_card(store, it))
                                .child(when(
                                    move || {
                                        !is_running.get() && checkpoint_info.with(Option::is_some)
                                    },
                                    move || {
                                        let (run_id, has_snap) = checkpoint_info
                                            .get_untracked()
                                            .unwrap_or_else(|| (RunId::from(""), false));
                                        turn_checkpoint_bar(store, run_id, has_snap)
                                    },
                                ))
                                .child(when(
                                    move || spawned_lanes.with(|l| !l.is_empty()),
                                    move || inline_spawned_children_strip(store, spawned_lanes),
                                ))
                        },
                    ))
                    .child(each(
                        unsent_items,
                        |e: &FailedUnsentMessage| e.id.to_string(),
                        move |entry, _| failed_unsent_card(store, entry),
                    )),
            ),
        );

    let jump_pill = when(
        move || !near_bottom.get() && items.with(|l| !l.is_empty()),
        move || {
            view()
                .absolute()
                .bottom(px(12.0))
                .left(px(0.0))
                .right(px(0.0))
                .items_center()
                .pointer_events(nsh_core::PointerEvents::BoxNone)
                .child(
                    ui::tokens::apply_glass_surface(
                        view()
                            .test_id("jump-to-latest-btn")
                            .role(AccessibilityRole::Button)
                            .label("回到最新")
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .px_3p5()
                            .h(px(34.0)),
                        ui::surface_bg,
                        17.0,
                    )
                    .on_press(move || {
                        near_bottom.set(true);
                        scroll_ref.scroll_to_end(true);
                    })
                    .child(icon(Icon::ChevronDown, 13.0, ui::fg))
                    .child(
                        text("回到最新")
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::fg),
                    ),
                )
        },
    );

    let composer_width = signal(800.0_f32);
    let options_open = signal(false);
    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    let compact_mode = computed(move || is_mobile || composer_width.get() < 460.0);

    view()
        .flex_1()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .on_layout(move |b: &Bounds<Points>| {
            let w = b.size.width.0;
            if (composer_width.get_untracked() - w).abs() >= 2.0 {
                composer_width.set(w);
            }
        })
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
                    .child(icon_button(
                        "workspace-notice-dismiss",
                        Icon::Close,
                        "关闭提示",
                        || false,
                        || false,
                        move || store.dismiss_notice(),
                    ))
            },
        ))
        .child(relation)
        .child(transcript_find_bar(store))
        // Mount empty-composer `↑` / `↓` history bindings ONLY when allowed so arrows keep
        // moving carets normally while editing multi-line text.
        .child(when(
            move || can_recall_up.get(),
            move || {
                on_key_with(
                    "up",
                    KeyOptions {
                        when: When::Always,
                        repeat: true,
                        ..Default::default()
                    },
                    move |_| store.step_prompt_history(-1),
                );
                view()
            },
        ))
        .child(when(
            move || can_recall_down.get(),
            move || {
                on_key_with(
                    "down",
                    KeyOptions {
                        when: When::Always,
                        repeat: true,
                        ..Default::default()
                    },
                    move |_| store.step_prompt_history(1),
                );
                view()
            },
        ))
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .relative()
                .child(stream)
                .child(jump_pill),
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
                                } else if app.active_thread().is_some_and(|t| {
                                    t.delegate_status == Some(TaskStatus::Cancelled)
                                }) {
                                    SharedString::from("委派任务已取消，当前线程只读")
                                } else {
                                    SharedString::from(
                                        "席位受阻：当前席位线程只读，等待首选节点或主助手恢复",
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
            view()
                .w_full()
                .items_center()
                .gap_1()
                .child(assist_popovers(store))
                .child(when(
                    move || store.read(|app| app.show_demo_controls),
                    move || {
                        view()
                            .flex_row()
                            .items_center()
                            .gap_0p5()
                            .flex_wrap()
                            .child(quiet_button(
                                "stream-sim-btn",
                                "演示逐字回复",
                                || false,
                                || false,
                                move || store.simulate_live_stream(),
                            ))
                            .child(quiet_button(
                                "interrupt-sim-btn",
                                "模拟中断",
                                || false,
                                || false,
                                move || store.simulate_interrupted_turn(),
                            ))
                    },
                ))
                .child(run_activity_strip(store, is_running))
                .child(prompt_queue_strip(store, is_running))
                .child(when(
                    move || compact_mode.get(),
                    move || composer_compact_options_tray(store, options_open),
                )),
            mention_chips(store),
            move || store.read_composer(|app| app.composer.draft.clone()),
            move || store.read_composer(|app| app.composer.composing),
            move || store.read(|app| app.is_unpaired()),
            move || store.read(|app| app.composer.attachments.clone()),
            move || {
                store.read(|app| {
                    let running = app.active_thread().is_some_and(|t| {
                        t.current_run.is_some() || t.status == ThreadStatus::Running
                    });
                    if running {
                        return "正在执行本轮，输入可直接插话…".to_owned();
                    }
                    match app.active_thread().and_then(|t| t.agent_override.as_ref()) {
                        Some(spec) => {
                            if cfg!(target_os = "android") || os() == Os::Android {
                                format!("给 {} 发消息…", agent_spec_label(Some(spec)))
                            } else {
                                format!("给 {} 发消息，⌘V 粘贴截图…", agent_spec_label(Some(spec)))
                            }
                        }
                        None => {
                            if cfg!(target_os = "android") || os() == Os::Android {
                                "输入消息…".to_owned()
                            } else {
                                "输入消息，⌘V 粘贴截图…".to_owned()
                            }
                        }
                    }
                })
            },
            input_ref,
            composer_left_bar(store, composer_width, options_open),
            composer_right_bar(store, is_running),
            callbacks,
        ))
}

/// `活页` toggle for a conversation header (thread workbench and `主对话`): opens `产物与文件`
/// (which points at the Diff when the lane changed files); a quiet count of changed files; `⌘\`.
pub(crate) fn inspector_toggle_button(store: AppStore, test_id: &str) -> impl IntoElement {
    let artifacts_open = computed(move || {
        store.read(|app| matches!(app.inspector, Some(InspectorState::ThreadArtifact(_))))
    });
    let changed = computed(move || store.read(DesktopAppState::active_lane_changed_files));
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .child(icon_label_button(
            test_id,
            Icon::Panel,
            move || {
                let n = changed.get();
                SharedString::from(if n > 0 {
                    format!("活页 {n}")
                } else {
                    "活页".to_owned()
                })
            },
            "⌘\\ 展开 / 收起活页",
            ButtonTone::Quiet,
            move || artifacts_open.get(),
            || false,
            move || {
                if artifacts_open.get_untracked() {
                    store.close_inspector();
                } else {
                    store.open_files_inspector();
                }
            },
        ))
}

fn relation_navigation(store: AppStore) -> impl IntoElement {
    let expanded = signal(false);
    let seen_lane = stored(None::<LaneId>);
    let lane = computed(move || store.read(|app| app.active_lane.clone()));
    effect(move || {
        let current = lane.get();
        seen_lane.with(|seen| {
            if seen.as_ref() != Some(&current) {
                *seen = Some(current);
                expanded.set(false);
            }
        });
    });

    let parent = computed(move || {
        store.read(|app| {
            app.active_thread()
                .and_then(|thread| thread.parent_lane.as_ref())
                .and_then(|parent| app.session.store.threads.get(parent))
                .cloned()
        })
    });
    let children = computed(move || {
        store.read(|app| {
            let parent_lane = app.active_lane.clone();
            let mut rows: Vec<ThreadView> = app
                .session
                .store
                .threads
                .values()
                .filter(|thread| {
                    thread.relation == Some(ThreadRelation::Delegate)
                        && thread.parent_lane.as_ref() == Some(&parent_lane)
                })
                .cloned()
                .collect();
            rows.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            rows
        })
    });
    let summary = computed(move || {
        store.read(|app| {
            app.active_thread()
                .and_then(|thread| thread.children_summary)
        })
    });
    let has_navigation = computed(move || parent.get().is_some() || summary.get().is_some());
    let summary_text = computed(move || {
        let Some(s) = summary.get() else {
            return SharedString::from("");
        };
        children_summary_label(s)
    });
    let parent_name = computed(move || {
        parent
            .get()
            .and_then(|thread| thread.title)
            .unwrap_or_else(|| "父线程".to_owned())
    });

    when(
        move || has_navigation.get(),
        move || {
            view()
                .test_id("thread-relation")
                .flex_col()
                .gap_1()
                .px_4()
                .py_1()
                .child(when(
                    move || parent.get().is_some(),
                    move || {
                        quiet_button(
                            "thread-parent-back",
                            move || SharedString::from(format!("‹ 返回 {}", parent_name.get())),
                            || false,
                            || false,
                            move || {
                                if let Some(parent) = parent.get_untracked() {
                                    store.select_thread(parent.id);
                                }
                            },
                        )
                    },
                ))
                .child(when(
                    move || summary.get().is_some(),
                    move || {
                        view()
                            .test_id("thread-children-disclosure")
                            .role(AccessibilityRole::Button)
                            .focusable(true)
                            .label("查看直接子线程")
                            .accessibility_state(move || AccessibilityState {
                                expanded: Some(expanded.get()),
                                ..Default::default()
                            })
                            .on_press(move || expanded.update(|open| *open = !*open))
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .min_h(px(28.0))
                            .rounded(px(6.0))
                            .hover(|s| s.bg(ui::accent_bg))
                            .child(when(
                                move || expanded.get(),
                                || icon(Icon::ChevronDown, 13.0, ui::muted_fg),
                            ))
                            .child(when(
                                move || !expanded.get(),
                                || icon(Icon::ChevronRight, 13.0, ui::muted_fg),
                            ))
                            .child(
                                text(move || {
                                    let label = summary_text.get();
                                    if label.is_empty() {
                                        SharedString::from("子线程")
                                    } else {
                                        label
                                    }
                                })
                                .text_xs()
                                .text_color(ui::muted_fg),
                            )
                    },
                ))
                .child(when(
                    move || expanded.get() && !children.with(Vec::is_empty),
                    move || {
                        scroll()
                            .test_id("thread-children-list")
                            .max_h(px(180.0))
                            .child(view().gap_0p5().child(each(
                                children,
                                |thread: &ThreadView| thread.id.0.clone(),
                                move |thread, _| {
                                    let lane = thread.get_untracked().id;
                                    let lane_press = lane.clone();
                                    let row_id = format!("thread-child-{}", lane.0);
                                    clickable_row(
                                        &row_id,
                                        move || store.read(|app| app.active_lane == lane),
                                        move || store.select_thread(lane_press.clone()),
                                        child_relation_row(store, thread),
                                    )
                                },
                            )))
                    },
                ))
        },
    )
}

fn children_summary_label(summary: ChildrenSummary) -> SharedString {
    let mut parts = vec![format!("子线程 {}", summary.total)];
    for (label, count) in [
        ("排队", summary.queued),
        ("运行", summary.running),
        ("等待", summary.waiting),
        ("中断", summary.interrupted),
        ("完成", summary.done),
        ("失败", summary.failed),
        ("已停", summary.stopped),
        ("已取消", summary.cancelled),
        ("空闲", summary.idle),
    ] {
        if count > 0 {
            parts.push(format!("{label} {count}"));
        }
    }
    SharedString::from(parts.join(" · "))
}

fn child_relation_row(store: AppStore, thread: ReadSignal<ThreadView>) -> impl IntoElement {
    let lane = thread.get_untracked().id;
    let title = computed(move || {
        thread.with(|child| {
            SharedString::from(child.title.clone().unwrap_or_else(|| child.id.0.clone()))
        })
    });
    let status = computed(move || thread.with(child_relation_status));
    let agent = computed(move || {
        store.read(|app| {
            let child = thread.get();
            child
                .current_run
                .as_ref()
                .and_then(|run_id| app.session.store.runs.get(run_id))
                .map(|run| agent_spec_label(Some(&run.agent)))
                .or_else(|| {
                    child
                        .delegate_agent
                        .as_ref()
                        .map(|agent| agent_spec_label(Some(agent)))
                })
        })
    });
    view()
        .test_id(&format!("thread-child-row-{}", lane.0))
        .flex_row()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .child(status_dot(move || child_status_color(&status.get())))
        .child(
            text(move || title.get())
                .flex_1()
                .min_w(px(0.0))
                .text_xs()
                .number_of_lines(1)
                .text_color(ui::fg),
        )
        .child(
            text(move || SharedString::from(status.get()))
                .text_xs()
                .text_color(ui::muted_fg),
        )
        .child(when(
            move || agent.get().is_some(),
            move || {
                text(move || SharedString::from(agent.get().unwrap_or_default()))
                    .text_xs()
                    .text_color(ui::muted_fg)
            },
        ))
}

fn child_relation_status(thread: &ThreadView) -> String {
    if let Some(status) = thread.delegate_status {
        return match status {
            TaskStatus::Queued => "排队",
            TaskStatus::Running => "运行",
            TaskStatus::Waiting | TaskStatus::WaitingNode => "等待",
            TaskStatus::NeedsYou => match thread.last_run_status {
                Some(RunStatus::Stopped) => "已停",
                Some(RunStatus::Interrupted | RunStatus::Fenced) => "中断",
                _ => "需处理",
            },
            TaskStatus::Done => "完成",
            TaskStatus::Failed => "失败",
            TaskStatus::Cancelled => "已取消",
        }
        .to_owned();
    }
    match thread.last_run_status {
        Some(RunStatus::Starting | RunStatus::Running) => "运行".to_owned(),
        Some(RunStatus::Stopped) => "已停".to_owned(),
        Some(RunStatus::Interrupted | RunStatus::Fenced) => "中断".to_owned(),
        Some(RunStatus::Done) => "完成".to_owned(),
        Some(RunStatus::Failed) => "失败".to_owned(),
        None => match thread.status {
            ThreadStatus::Queued => "排队",
            ThreadStatus::Running => "运行",
            ThreadStatus::Waiting => "等待",
            ThreadStatus::Interrupted => "中断",
            ThreadStatus::Idle | ThreadStatus::Archived => "空闲",
        }
        .to_owned(),
    }
}

fn child_status_color(status: &str) -> AdaptiveColor {
    match status {
        "运行" => ui::status_online_color(),
        "等待" | "需处理" | "排队" => ui::status_pending_color(),
        "失败" | "已取消" => ui::status_danger_color(),
        "完成" => ui::status_online_color(),
        _ => ui::muted_fg(),
    }
}

fn turn_checkpoint_bar(store: AppStore, run_id: RunId, has_snapshot: bool) -> impl IntoElement {
    let raw = run_id.0.clone();
    let bar_id = format!("turn-checkpoint-{raw}");
    let rewind_files_id = format!("checkpoint-rewind-files-{raw}");
    let rewind_chat_id = format!("checkpoint-rewind-chat-{raw}");
    let fork_id = format!("checkpoint-fork-{raw}");
    let diff_id = format!("checkpoint-diff-{raw}");
    let run_for_files = run_id.clone();
    let run_for_chat = run_id.clone();
    let run_for_fork = run_id;
    let unpaired = move || store.read(|app| app.is_unpaired());

    view()
        .test_id(&bar_id)
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap_1()
        .child(when(
            move || has_snapshot,
            move || {
                let rid = run_for_files.clone();
                let tid = rewind_files_id.clone();
                quiet_button(
                    &tid,
                    "回退到此轮（含文件）",
                    || false,
                    unpaired,
                    move || {
                        let lane = store.read_untracked(|app| app.active_lane.clone());
                        store.rewind_thread(lane, rid.clone(), true);
                    },
                )
            },
        ))
        .child(quiet_button(
            &rewind_chat_id,
            if has_snapshot {
                "仅回退对话"
            } else {
                "回退到此轮"
            },
            || false,
            unpaired,
            move || {
                let lane = store.read_untracked(|app| app.active_lane.clone());
                store.rewind_thread(lane, run_for_chat.clone(), false);
            },
        ))
        .child(quiet_button(
            &fork_id,
            "从此分叉",
            || false,
            unpaired,
            move || {
                let (lane, has_workdir) = store.read_untracked(|app| {
                    (
                        app.active_lane.clone(),
                        app.active_thread()
                            .and_then(|t| t.workdir.as_ref())
                            .is_some(),
                    )
                });
                store.fork_thread(lane, Some(run_for_fork.clone()), None, has_workdir);
            },
        ))
        .child(when(
            move || has_snapshot,
            move || {
                quiet_button(
                    &diff_id,
                    "看 Diff",
                    || false,
                    || false,
                    move || store.open_diff_inspector(None),
                )
            },
        ))
}

fn inline_spawned_children_strip(store: AppStore, lanes: Memo<Vec<LaneId>>) -> impl IntoElement {
    view().gap_1p5().child(each(
        lanes,
        |lane: &LaneId| lane.0.clone(),
        move |lane_sig, _| {
            let lane = lane_sig.get_untracked();
            let card_id = format!("inline-delegate-card-{}", lane.0);
            let open_id = format!("inline-delegate-open-{}", lane.0);
            let split_id = format!("inline-delegate-split-{}", lane.0);
            let lane_for_meta = lane.clone();
            let lane_for_open = lane.clone();
            let lane_for_split = lane;
            let meta = computed(move || {
                store.read(|app| {
                    let thread = app.session.store.threads.get(&lane_for_meta)?;
                    let title = thread
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&thread.id.0)
                        .to_owned();
                    let status = child_relation_status(thread);
                    let agent = thread
                        .current_run
                        .as_ref()
                        .and_then(|run_id| app.session.store.runs.get(run_id))
                        .map(|run| agent_spec_label(Some(&run.agent)))
                        .or_else(|| {
                            thread
                                .delegate_agent
                                .as_ref()
                                .map(|a| agent_spec_label(Some(a)))
                        });
                    let hint = app
                        .session
                        .store
                        .progress_by_lane
                        .get(&lane_for_meta)
                        .and_then(|p| {
                            [&p.done, &p.next, &p.goal]
                                .into_iter()
                                .map(|s| s.trim())
                                .find(|s| !s.is_empty())
                                .map(str::to_owned)
                        });
                    Some((title, status, agent, hint))
                })
            });
            when(
                move || meta.with(Option::is_some),
                move || {
                    let card_id = card_id.clone();
                    let open_id = open_id.clone();
                    let split_id = split_id.clone();
                    let lane_open = lane_for_open.clone();
                    let lane_split = lane_for_split.clone();
                    view()
                        .test_id(&card_id)
                        .px_3()
                        .py_2()
                        .gap_1()
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::card_bg)
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_1p5()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .child(status_dot(move || {
                                            meta.with(|m| {
                                                m.as_ref()
                                                    .map(|(_, s, _, _)| child_status_color(s))
                                                    .unwrap_or_else(ui::muted_fg)
                                            })
                                        }))
                                        .child(
                                            text(move || {
                                                meta.with(|m| {
                                                    SharedString::from(
                                                        m.as_ref()
                                                            .map(|(t, _, _, _)| t.clone())
                                                            .unwrap_or_default(),
                                                    )
                                                })
                                            })
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .number_of_lines(1)
                                            .text_color(ui::fg),
                                        )
                                        .child(pill_badge(
                                            move || {
                                                meta.with(|m| {
                                                    SharedString::from(
                                                        m.as_ref()
                                                            .map(|(_, s, _, _)| s.clone())
                                                            .unwrap_or_default(),
                                                    )
                                                })
                                            },
                                            false,
                                        ))
                                        .child(when(
                                            move || {
                                                meta.with(|m| {
                                                    m.as_ref()
                                                        .and_then(|(_, _, a, _)| a.as_ref())
                                                        .is_some()
                                                })
                                            },
                                            move || {
                                                text(move || {
                                                    meta.with(|m| {
                                                        SharedString::from(
                                                            m.as_ref()
                                                                .and_then(|(_, _, a, _)| a.clone())
                                                                .unwrap_or_default(),
                                                        )
                                                    })
                                                })
                                                .text_xs()
                                                .text_color(ui::muted_fg)
                                            },
                                        )),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_1()
                                        .child(quiet_button(
                                            &split_id,
                                            "分屏",
                                            || false,
                                            || false,
                                            move || {
                                                store.open_in_secondary_pane(lane_split.clone())
                                            },
                                        ))
                                        .child(quiet_button(
                                            &open_id,
                                            "进入会话 →",
                                            || false,
                                            || false,
                                            move || store.select_thread(lane_open.clone()),
                                        )),
                                ),
                        )
                        .child(when(
                            move || {
                                meta.with(|m| {
                                    m.as_ref().and_then(|(_, _, _, h)| h.as_ref()).is_some()
                                })
                            },
                            move || {
                                text(move || {
                                    meta.with(|m| {
                                        SharedString::from(
                                            m.as_ref()
                                                .and_then(|(_, _, _, h)| h.clone())
                                                .unwrap_or_default(),
                                        )
                                    })
                                })
                                .text_xs()
                                .number_of_lines(2)
                                .text_color(ui::muted_fg)
                            },
                        ))
                },
            )
        },
    ))
}

/// Wave D: Native CLI escape hatch + external session import menu for thread headers.
pub(crate) fn cli_escape_menu(store: AppStore) -> impl IntoElement {
    let has_session = computed(move || {
        store.read(|app| {
            app.active_thread()
                .and_then(|t| t.session_ref.as_deref())
                .is_some_and(|s| !s.trim().is_empty())
        })
    });
    let has_split = computed(move || store.read(|app| app.secondary_lane.is_some()));
    menu_select(
        "thread-cli-escape-menu",
        "原生 CLI 接管与分屏",
        "接管",
        60.0,
        move || {
            let mut opts = Vec::new();
            if has_session.get() {
                opts.push(MenuOption::new("copy_resume", "复制 CLI 恢复命令"));
                opts.push(MenuOption::new("handoff_pty", "释放并在内置终端接管"));
                opts.push(MenuOption::new("release_only", "仅释放后台进程"));
            }
            if has_split.get() {
                opts.push(MenuOption::new("close_split", "关闭右侧分屏"));
            } else {
                opts.push(MenuOption::new("open_split", "在右侧分屏打开当前线程"));
            }
            opts.push(MenuOption::new("import_ext", "导入外部 CLI 会话…"));
            opts
        },
        || None,
        move || store.read(|app| app.is_unpaired()),
        move |v: &str| {
            let lane = store.read_untracked(|app| app.active_lane.clone());
            match v {
                "copy_resume" => {
                    if let Some(cmd) = store.cli_resume_command_for_lane(&lane) {
                        store.copy_text(cmd, "CLI 恢复命令");
                    }
                }
                "handoff_pty" => store.handoff_thread_to_terminal(lane),
                "release_only" => store.release_thread_session(lane),
                "open_split" => store.open_in_secondary_pane(lane),
                "close_split" => store.close_secondary_pane(),
                "import_ext" => {
                    let cwd = store.read_untracked(|app| {
                        app.active_thread().and_then(|t| {
                            t.resolved_cwd
                                .clone()
                                .or_else(|| t.workdir.as_ref().map(|w| w.path.clone()))
                        })
                    });
                    store.open_external_sessions_modal(cwd);
                }
                _ => {}
            }
        },
    )
}

/// Wave D: Secondary side-by-side split stage pane with live streaming timeline and quick reply.
pub(crate) fn secondary_split_pane_view(store: AppStore) -> impl IntoElement {
    let sec_lane = computed(move || store.read(|app| app.secondary_lane.clone()));
    let sec_title = computed(move || {
        store.read(|app| {
            let Some(lane) = app.secondary_lane.as_ref() else {
                return SharedString::default();
            };
            let title = app
                .session
                .store
                .threads
                .get(lane)
                .and_then(|t| t.title.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&lane.0);
            SharedString::from(title.to_owned())
        })
    });
    let sec_status = computed(move || {
        store.read(|app| {
            let Some(lane) = app.secondary_lane.as_ref() else {
                return SharedString::default();
            };
            let Some(t) = app.session.store.threads.get(lane) else {
                return SharedString::default();
            };
            SharedString::from(match t.status {
                ThreadStatus::Running => "运行中",
                ThreadStatus::Waiting => "等你决定",
                ThreadStatus::Queued => "排队中",
                ThreadStatus::Interrupted => "已中断",
                ThreadStatus::Archived => "已归档",
                ThreadStatus::Idle => "空闲",
            })
        })
    });
    let sec_items = computed(move || {
        store.read(|app| {
            let Some(lane) = app.secondary_lane.as_ref() else {
                return Vec::new();
            };
            app.session
                .store
                .items_for_lane(lane)
                .iter()
                .filter(|it| !(it.kind == ItemKind::User && it.status == ItemStatus::Cancelled))
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    view()
        .test_id("secondary-split-pane")
        .flex_1()
        .min_w(px(280.0))
        .min_h(px(0.0))
        .flex_col()
        .bg(ui::surface_bg)
        .border_l_1()
        .border_color(ui::border_color)
        .child(
            view()
                .test_id("split-pane-header")
                .h(px(48.0))
                .px_4()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .border_b_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text(move || sec_title.get())
                                .test_id("split-pane-title")
                                .flex_1()
                                .min_w(px(0.0))
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .number_of_lines(1)
                                .text_color(ui::fg),
                        )
                        .child(pill_badge(move || sec_status.get(), false)),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .child(quiet_button(
                            "split-pane-swap-btn",
                            "对调 ⇄",
                            || false,
                            || false,
                            move || store.swap_split_panes(),
                        ))
                        .child(quiet_button(
                            "split-pane-promote-btn",
                            "主屏打开",
                            || false,
                            || false,
                            move || {
                                if let Some(lane) = sec_lane.get_untracked() {
                                    store.select_thread(lane);
                                    store.close_secondary_pane();
                                }
                            },
                        ))
                        .child(quiet_button(
                            "split-pane-close-btn",
                            "关闭",
                            || false,
                            || false,
                            move || store.close_secondary_pane(),
                        )),
                ),
        )
        .child(
            scroll()
                .test_id("split-pane-scroll")
                .flex_1()
                .min_h(px(0.0))
                .child(
                    view()
                        .w_full()
                        .px_4()
                        .py_3()
                        .gap_3()
                        .child(when(
                            move || sec_items.with(Vec::is_empty),
                            || empty_state("暂无消息"),
                        ))
                        .child(each(
                            sec_items,
                            |item: &TimelineItem| item.id.0.clone(),
                            move |item_sig, _| {
                                let is_user = item_sig.get_untracked().kind == ItemKind::User;
                                let label = match item_sig.get_untracked().kind {
                                    ItemKind::User => "我",
                                    ItemKind::Assistant => "助手",
                                    ItemKind::Tool => "工具",
                                    ItemKind::Thought => "思考",
                                    ItemKind::Plan => "计划",
                                    ItemKind::Notice => "通知",
                                };
                                view()
                                    .w_full()
                                    .px_3()
                                    .py_2()
                                    .gap_1()
                                    .rounded(px(10.0))
                                    .border_1()
                                    .border_color(ui::border_color)
                                    .bg(if is_user { ui::surface_bg } else { ui::card_bg })
                                    .child(
                                        text(label)
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ui::muted_fg),
                                    )
                                    .child(
                                        text(move || {
                                            item_sig.with(|i| {
                                                let body = i
                                                    .text
                                                    .as_deref()
                                                    .filter(|s| !s.is_empty())
                                                    .or_else(|| {
                                                        i.tool.as_ref().map(|t| t.title.as_str())
                                                    })
                                                    .unwrap_or("");
                                                SharedString::from(body.to_owned())
                                            })
                                        })
                                        .select_text()
                                        .text_sm()
                                        .line_height(px(20.0))
                                        .text_color(ui::fg),
                                    )
                            },
                        )),
                ),
        )
        .child(
            view()
                .px_3()
                .py_2()
                .flex_row()
                .items_center()
                .gap_2()
                .border_t_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .child(view().flex_1().min_w(px(0.0)).child(ime_input_field(
                    "split-pane-input",
                    "在右侧分屏快速回复或插话…",
                    move || store.read(|app| app.is_unpaired()),
                    move || store.read(|app| app.secondary_composer_draft.clone()),
                    move |v| store.set_secondary_composer_draft(v.to_owned()),
                    move |_| store.send_secondary_composer(),
                )))
                .child(action_button(
                    "split-pane-send-btn",
                    "发送",
                    true,
                    move || {
                        store.read(|app| {
                            app.is_unpaired() || app.secondary_composer_draft.trim().is_empty()
                        })
                    },
                    move || store.send_secondary_composer(),
                )),
        )
}

/// Wave D: Opt-in modal listing read-only redacted external local CLI sessions to import & resume.
pub(crate) fn external_sessions_modal(store: AppStore) -> impl IntoElement {
    let sessions = computed(move || store.read(|app| app.external_sessions.clone()));
    let loading = computed(move || store.read(|app| app.external_sessions_loading));
    let error = computed(move || store.read(|app| app.external_sessions_error.clone()));

    view()
        .test_id("external-sessions-modal")
        .absolute()
        .inset(px(0.0))
        .z_index(45)
        .items_center()
        .justify_center()
        .px_6()
        .py_8()
        .child(
            view()
                .test_id("external-sessions-backdrop")
                .absolute()
                .inset(px(0.0))
                .bg(ui::backdrop_color)
                .role(AccessibilityRole::Button)
                .label("关闭外部会话弹窗")
                .on_press(move || store.close_external_sessions_modal()),
        )
        .child(
            view()
                .w_full()
                .max_w(px(620.0))
                .max_h(px(560.0))
                .p_5()
                .gap_3()
                .rounded(px(14.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .shadow_lg()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            view()
                                .gap_0p5()
                                .child(
                                    text("导入外部 CLI 会话")
                                        .text_base()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(ui::fg),
                                )
                                .child(
                                    text("只读扫描本机 Claude / Codex 会话摘要（已脱敏，绝不碰凭证），点选后将在新线程中直接续接。")
                                        .text_xs()
                                        .text_color(ui::muted_fg),
                                ),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(quiet_button(
                                    "external-sessions-refresh-btn",
                                    "全部目录",
                                    || false,
                                    move || loading.get(),
                                    move || store.refresh_external_sessions(None),
                                ))
                                .child(quiet_button(
                                    "external-sessions-close-btn",
                                    "关闭",
                                    || false,
                                    || false,
                                    move || store.close_external_sessions_modal(),
                                )),
                        ),
                )
                .child(when(
                    move || error.with(Option::is_some),
                    move || {
                        text(move || SharedString::from(error.get().unwrap_or_default()))
                            .text_xs()
                            .text_color(ui::status_danger_color)
                    },
                ))
                .child(when(
                    move || loading.get(),
                    || {
                        text("正在向在线节点扫描本地会话…")
                            .text_xs()
                            .text_color(ui::muted_fg)
                    },
                ))
                .child(
                    scroll()
                        .flex_1()
                        .min_h(px(160.0))
                        .child(
                            view()
                                .gap_2()
                                .child(when(
                                    move || !loading.get() && sessions.with(Vec::is_empty),
                                    || empty_state("未发现可导入的外部会话"),
                                ))
                                .child(each(
                                    sessions,
                                    |s: &ut_protocol::api::views::ExternalSessionSummary| {
                                        format!("{}:{}", s.agent.0, s.session_ref)
                                    },
                                    move |sess_sig, idx| {
                                        let btn_id = format!(
                                            "attach-external-session-{}",
                                            idx.get_untracked()
                                        );
                                        let sess_for_click = sess_sig.get_untracked();
                                        let agent_label = sess_for_click.agent.0.clone();
                                        let title = sess_for_click
                                            .title
                                            .clone()
                                            .unwrap_or_else(|| sess_for_click.session_ref.clone());
                                        let cwd_line = sess_for_click
                                            .cwd
                                            .clone()
                                            .unwrap_or_else(|| sess_for_click.session_ref.clone());
                                        view()
                                            .px_3()
                                            .py_2p5()
                                            .gap_1p5()
                                            .rounded(px(10.0))
                                            .border_1()
                                            .border_color(ui::border_color)
                                            .bg(ui::card_bg)
                                            .child(
                                                view()
                                                    .flex_row()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(
                                                        view()
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .flex_row()
                                                            .items_center()
                                                            .gap_2()
                                                            .child(pill_badge(
                                                                SharedString::from(agent_label),
                                                                false,
                                                            ))
                                                            .child(
                                                                text(SharedString::from(title))
                                                                    .flex_1()
                                                                    .min_w(px(0.0))
                                                                    .text_sm()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .number_of_lines(1)
                                                                    .text_color(ui::fg),
                                                            ),
                                                    )
                                                    .child(action_button(
                                                        &btn_id,
                                                        "导入接管",
                                                        true,
                                                        move || store.read(|app| app.is_unpaired()),
                                                        move || {
                                                            store.attach_external_session(
                                                                sess_for_click.clone(),
                                                            );
                                                        },
                                                    )),
                                            )
                                            .child(
                                                text(SharedString::from(cwd_line))
                                                    .text_xs()
                                                    .font_family("ui-monospace")
                                                    .number_of_lines(1)
                                                    .text_color(ui::muted_fg),
                                            )
                                    },
                                )),
                        ),
                ),
        )
}

/// Project thread body under the single `<项目> / <线程>` header (`renderThreadWorkbench`): the
/// inline pending strip and the conversation; thread controls live in the composer bar.
pub(crate) fn thread_workspace_view(store: AppStore) -> impl IntoElement {
    view()
        .flex_1()
        .min_w(px(0.0))
        .child(thread_inline_waiting_strip(store))
        .child(lane_conversation_view(store))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_engine::{EngineConfig, Points, Root, Size};
    use nsh_testing::Headless;
    use ut_protocol::api::types::{BlobRef, ItemId, Origin};

    #[component]
    fn ConversationTestApp() -> impl IntoElement {
        let mut state = DesktopAppState::new_connected_demo();
        state.open_main_chat();
        let lane = state.active_lane.clone();
        let inputs = [
            ("owner", Some(OriginKind::Owner)),
            ("job", Some(OriginKind::Job)),
            ("system", Some(OriginKind::System)),
            ("other", Some(OriginKind::Other)),
            ("unknown", None),
        ]
        .into_iter()
        .map(|(id, kind)| TimelineItem {
            id: ItemId::from(id),
            lane: lane.clone(),
            run_id: None,
            kind: ItemKind::User,
            status: ItemStatus::Done,
            ts: 1,
            ended_at: None,
            author: None,
            text: None,
            truncated: false,
            tool: None,
            origin: kind.map(|kind| Origin {
                kind,
                label: "示例".into(),
            }),
            input: None,
            attachments: vec![BlobRef::from("blob:example")],
            linked_lane: None,
            linked_status: None,
        })
        .collect();
        state.session.store.items_by_lane.insert(lane, inputs);
        let store = AppStore::from_state(state);
        provide_context(store);
        lane_conversation_view(store)
    }

    #[component]
    fn DelegateTestApp() -> impl IntoElement {
        crate::views::main_chat::main_chat_view(delegate_store(false))
    }

    #[component]
    fn ProjectDelegateTestApp() -> impl IntoElement {
        crate::views::project::project_workbench_view(delegate_store(true))
    }

    fn delegate_store(project: bool) -> AppStore {
        let mut state = DesktopAppState::new_connected_demo();
        if project {
            let id = state
                .session
                .store
                .threads
                .values()
                .find(|t| t.project_id.is_some() && t.status == ThreadStatus::Idle)
                .unwrap()
                .id
                .clone();
            state.select_thread(id);
        } else {
            state.open_main_chat();
        }
        let parent_lane = state.active_lane.clone();
        let child_lane = LaneId::from("task:demo_child");
        let parent = state.session.store.threads.get_mut(&parent_lane).unwrap();
        parent.title = Some(
            if project {
                "示例项目线程"
            } else {
                "主对话"
            }
            .into(),
        );
        parent.children_summary = Some(ChildrenSummary {
            total: 1,
            failed: 1,
            ..Default::default()
        });
        let child = ThreadView {
            kind: ut_protocol::api::views::ThreadKind::Task,
            children_summary: None,
            task_id: Some(ut_protocol::api::types::TaskId::from("demo_child")),
            relation: Some(ThreadRelation::Delegate),
            parent_lane: Some(parent_lane),
            title: Some("整理示例资料".to_owned()),
            status: ThreadStatus::Idle,
            current_run: None,
            last_run_status: Some(RunStatus::Failed),
            delegate_status: Some(TaskStatus::Failed),
            delegate_agent: Some(AgentSpec {
                agent: ut_protocol::api::types::AgentId::from("agy"),
                model: None,
                thinking: None,
            }),
            id: child_lane,
            ..parent.clone()
        };
        state.session.store.threads.insert(child.id.clone(), child);
        let store = AppStore::from_state(state);
        provide_context(store);
        store
    }

    #[test]
    fn delegate_main_chat_round_trip() -> Result<(), String> {
        delegate_round_trip(Root::of::<DelegateTestApp>(), "主对话")
    }

    #[test]
    fn delegate_project_round_trip() -> Result<(), String> {
        delegate_round_trip(Root::of::<ProjectDelegateTestApp>(), "示例项目线程")
    }

    fn delegate_round_trip(root: Root, name: &str) -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(960.0), Points(900.0)),
            ..EngineConfig::new(root)
        })
        .expect("delegate fixture");
        app.wait_for("id:thread-relation")?;
        app.wait_for("text:子线程 1 · 失败 1")?;
        assert!(!app.screen().matches("id:thread-children-list")?);
        app.press("id:thread-children-disclosure")?;
        app.wait_for("id:thread-children-list")?;
        app.wait_for("text:整理示例资料")?;
        app.wait_for("text:agy")?;
        app.wait_for("id:thread-children-list >> text:失败")?;
        app.press("id:thread-child-task:demo_child")?;
        app.wait_for("id:thread-parent-back")?;
        app.wait_for(&format!("text:‹ 返回 {name}"))?;
        assert!(!app.screen().matches("id:thread-children-disclosure")?);
        app.press("id:thread-parent-back")?;
        app.wait_for("id:thread-children-disclosure")?;
        assert!(!app.screen().matches("id:thread-parent-back")?);
        assert!(!app.screen().matches("id:thread-children-list")?);
        Ok(())
    }

    fn conversation() -> Headless {
        Headless::start(EngineConfig {
            viewport: Size::new(Points(960.0), Points(900.0)),
            ..EngineConfig::new(Root::of::<ConversationTestApp>())
        })
        .expect("conversation fixture")
    }

    #[test]
    fn only_owner_inputs_get_owner_bubbles_and_all_keep_attachments() -> Result<(), String> {
        let mut app = conversation();
        app.wait_for("id:user-msg-owner >> text:附件 1 个")?;
        for (id, source) in [
            ("job", "定时任务 · 示例"),
            ("system", "系统 · 示例"),
            ("other", "他人 · 示例"),
            ("unknown", "来源未知"),
        ] {
            assert!(!app.screen().matches(&format!("id:user-msg-{id}"))?);
            app.wait_for(&format!("id:source-msg-{id} >> text:{source}"))?;
            app.wait_for(&format!("id:source-msg-{id} >> text:附件 1 个"))?;
        }
        Ok(())
    }

    #[test]
    fn button_and_key_complete_before_executing_and_send_unmatched_text() -> Result<(), String> {
        let mut app = conversation();
        app.wait_for("id:composer-input")?;
        for button in [false, true] {
            app.type_text("id:composer-input", "/comp")?;
            app.wait_for("id:composer-send >> text:补全")?;
            if button {
                app.press("id:composer-send")?;
            } else {
                app.submit("id:composer-input")?;
            }
            assert_eq!(
                app.screen().input_text("id:composer-input")?,
                Some("/compact")
            );
            app.wait_for("id:composer-send >> text:执行")?;
            app.clear("id:composer-input")?;
        }
        for draft in ["/zzzz-no-match", "示例 @zzzz-no-match"] {
            app.type_text("id:composer-input", draft)?;
            app.submit("id:composer-input")?;
            assert_eq!(app.screen().input_text("id:composer-input")?, Some(""));
            assert!(app.screen().shows(draft));
        }
        Ok(())
    }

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

    #[component]
    fn RunningQueueTestApp() -> impl IntoElement {
        let mut state = DesktopAppState::new_connected_demo();
        state.open_main_chat();
        let lane = state.active_lane.clone();
        if let Some(fake) = state.session.transport.fake_mut()
            && let Some(t) = fake.hub.threads.get_mut(&lane)
        {
            t.status = ThreadStatus::Running;
            t.current_run = Some(ut_protocol::api::types::RunId::from("run_ui_q"));
        }
        if let Some(t) = state.session.store.threads.get_mut(&lane) {
            t.status = ThreadStatus::Running;
            t.current_run = Some(ut_protocol::api::types::RunId::from("run_ui_q"));
        }
        let store = AppStore::from_state(state);
        provide_context(store);
        lane_conversation_view(store)
    }

    #[test]
    fn running_thread_queue_strip_supports_enqueue_reorder_recall_and_pause_on_stop()
    -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(960.0), Points(900.0)),
            ..EngineConfig::new(Root::of::<RunningQueueTestApp>())
        })
        .expect("running queue fixture");

        app.wait_for("id:run-activity-strip")?;
        app.wait_for("id:composer-queue-btn")?;

        // Queue two follow-up prompts while running (backed by hub durable queue).
        app.type_text("id:composer-input", "队列任务一")?;
        app.press("id:composer-queue-btn")?;
        app.wait_for("id:prompt-queue-strip")?;
        app.wait_for("text:队列任务一")?;

        app.type_text("id:composer-input", "队列任务二")?;
        app.press("id:composer-queue-btn")?;
        app.wait_for("text:队列任务二")?;

        // Move item 2 up, then recall the head item into the composer.
        app.press("text:上移")?;
        app.press("text:撤回 >> nth=0")?;
        assert_eq!(
            app.screen().input_text("id:composer-input")?,
            Some("队列任务二"),
            "moved-up prompt should be at index 0 and recall into composer"
        );

        // Clicking stop pauses the remaining queue item cleanly on the hub instead of auto-sending.
        app.press("id:stop-run-btn")?;
        app.wait_for("id:queue-resume-btn")?;
        app.press("id:queue-clear-btn")?;
        assert!(!app.screen().matches("id:prompt-queue-strip")?);
        Ok(())
    }

    #[component]
    fn DelegateLoopTestApp() -> impl IntoElement {
        delegate_loop(false)
    }

    #[component]
    fn FilteredDelegateTestApp() -> impl IntoElement {
        delegate_loop(true)
    }

    fn delegate_loop(search: bool) -> impl IntoElement {
        let mut state = DesktopAppState::new_connected_demo();
        state.open_main_chat();
        let main_lane = state.active_lane.clone();
        let child_lane = LaneId::from("task:t_child");
        let spawn_run = RunId::from("run_spawn_1");

        let mut child_thread = state
            .session
            .store
            .threads
            .get(&main_lane)
            .expect("main thread")
            .clone();
        child_thread.id = child_lane.clone();
        child_thread.kind = ut_protocol::api::views::ThreadKind::Task;
        child_thread.title = Some("排查流式推送".into());
        child_thread.project_id = None;
        child_thread.task_id = Some(ut_protocol::api::types::TaskId::from("t_child"));
        child_thread.role = ut_protocol::api::types::RoleName::Main;
        child_thread.status = ThreadStatus::Idle;
        child_thread.current_run = None;
        child_thread.agent_override = None;
        child_thread.last_item_at = Some(200);
        child_thread.created_at = 100;
        child_thread.relation = Some(ThreadRelation::Delegate);
        child_thread.parent_lane = Some(main_lane.clone());
        child_thread.parent_run = Some(spawn_run.clone());
        child_thread.children_summary = None;
        child_thread.last_run_status = Some(RunStatus::Done);
        child_thread.delegate_status = Some(TaskStatus::Done);
        child_thread.delegate_agent = Some(AgentSpec {
            agent: ut_protocol::api::types::AgentId::from("claude"),
            model: Some("sonnet".into()),
            thinking: None,
        });
        state
            .session
            .store
            .threads
            .insert(child_lane.clone(), child_thread);
        state.session.store.items_by_lane.insert(
            main_lane.clone(),
            vec![
                TimelineItem {
                    id: ItemId::from("it_spawn_1"),
                    lane: main_lane.clone(),
                    run_id: Some(spawn_run),
                    kind: ItemKind::Assistant,
                    status: ItemStatus::Done,
                    ts: 110,
                    ended_at: Some(120),
                    author: None,
                    text: Some("已派发子任务处理流式问题。".into()),
                    truncated: false,
                    tool: None,
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                },
                TimelineItem {
                    id: ItemId::from("in:ret_1"),
                    lane: main_lane.clone(),
                    run_id: None,
                    kind: ItemKind::User,
                    status: ItemStatus::Done,
                    ts: 210,
                    ended_at: None,
                    author: None,
                    text: Some("子任务「排查流式推送」已完成：已修复 Delta 过滤".into()),
                    truncated: false,
                    tool: None,
                    origin: Some(Origin {
                        kind: OriginKind::System,
                        label: "子任务回流".into(),
                    }),
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: Some(child_lane),
                    linked_status: Some("done".into()),
                },
            ],
        );
        if search {
            assert!(state.open_transcript_find_with_query("已修复".into()));
        }
        let store = AppStore::from_state(state);
        provide_context(store);
        crate::views::main_chat::main_chat_view(store)
    }

    #[test]
    fn delegate_anchor_follows_repeated_transcript_filter_changes() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(960.0), Points(900.0)),
            ..EngineConfig::new(Root::of::<FilteredDelegateTestApp>())
        })
        .expect("filtered delegate fixture");
        let card = "id:inline-delegate-card-task:t_child";
        app.wait_for(card)?;
        for _ in 0..3 {
            app.press("id:transcript-find-filter-btn")?;
            app.wait_for("id:delegate-return-in:ret_1")?;
            assert!(!app.screen().matches(card)?);
            app.press("id:transcript-find-filter-btn")?;
            app.wait_for(card)?;
        }
        Ok(())
    }

    #[test]
    fn delegate_inline_card_and_passive_return_banner_navigate_to_child() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(960.0), Points(900.0)),
            ..EngineConfig::new(Root::of::<DelegateLoopTestApp>())
        })
        .expect("delegate loop fixture");

        app.wait_for("id:route-title")?;
        assert!(app.screen().shows("主对话"));
        app.wait_for("id:inline-delegate-card-task:t_child >> text:排查流式推送")?;
        app.wait_for("id:delegate-return-in:ret_1 >> text:/已修复 Delta 过滤/")?;

        app.press("id:delegate-return-open-in:ret_1")?;
        // Project-less child thread uses its own title instead of hardcoded "主对话".
        app.wait_for("id:thread-parent-back")?;
        assert!(!app.screen().shows("早报"));
        assert!(app.screen().shows("排查流式推送"));
        Ok(())
    }

    #[component]
    fn CheckpointTestApp() -> impl IntoElement {
        let mut state = DesktopAppState::new_connected_demo();
        state.open_main_chat();
        let lane = state.active_lane.clone();
        let run1 = RunId::from("run_cp_1");
        let run2 = RunId::from("run_cp_2");
        let r1_view = ut_protocol::api::views::RunView {
            id: run1.clone(),
            lane: lane.clone(),
            status: RunStatus::Done,
            origin: Origin {
                kind: OriginKind::Owner,
                label: "我".into(),
            },
            agent: AgentSpec {
                agent: ut_protocol::api::types::AgentId::from("agy"),
                model: None,
                thinking: None,
            },
            requested_agent: None,
            effective_agent: None,
            effective_agent_status: None,
            effective_agent_source: None,
            node: None,
            epoch: None,
            attempt: 1,
            started_at: 100,
            ended_at: Some(150),
            stop_reason: None,
            native_tools_unrestricted: false,
            snapshot_ref: Some("refs/ut-snapshots/run_cp_1".into()),
            snapshot_commit: Some("abc1234".into()),
        };
        let r2_view = ut_protocol::api::views::RunView {
            id: run2.clone(),
            lane: lane.clone(),
            status: RunStatus::Done,
            origin: Origin {
                kind: OriginKind::Owner,
                label: "我".into(),
            },
            agent: AgentSpec {
                agent: ut_protocol::api::types::AgentId::from("agy"),
                model: None,
                thinking: None,
            },
            requested_agent: None,
            effective_agent: None,
            effective_agent_status: None,
            effective_agent_source: None,
            node: None,
            epoch: None,
            attempt: 1,
            started_at: 200,
            ended_at: Some(250),
            stop_reason: None,
            native_tools_unrestricted: false,
            snapshot_ref: None,
            snapshot_commit: None,
        };
        let cp_items = vec![
            TimelineItem {
                id: ItemId::from("cp_m1"),
                lane: lane.clone(),
                run_id: Some(run1.clone()),
                kind: ItemKind::Assistant,
                status: ItemStatus::Done,
                ts: 140,
                ended_at: Some(150),
                author: None,
                text: Some("检查点一回答".into()),
                truncated: false,
                tool: None,
                origin: None,
                input: None,
                attachments: Vec::new(),
                linked_lane: None,
                linked_status: None,
            },
            TimelineItem {
                id: ItemId::from("cp_m2"),
                lane: lane.clone(),
                run_id: Some(run2.clone()),
                kind: ItemKind::Assistant,
                status: ItemStatus::Done,
                ts: 240,
                ended_at: Some(250),
                author: None,
                text: Some("检查点二回答".into()),
                truncated: false,
                tool: None,
                origin: None,
                input: None,
                attachments: Vec::new(),
                linked_lane: None,
                linked_status: None,
            },
        ];
        if let Some(fake) = state.session.transport.fake_mut() {
            fake.hub.runs.insert(run1.clone(), r1_view.clone());
            fake.hub.runs.insert(run2.clone(), r2_view.clone());
            fake.hub
                .items_by_lane
                .insert(lane.clone(), cp_items.clone());
        }
        state.session.store.runs.insert(run1, r1_view);
        state.session.store.runs.insert(run2, r2_view);
        state.session.store.items_by_lane.insert(lane, cp_items);
        let store = AppStore::from_state(state);
        provide_context(store);
        lane_conversation_view(store)
    }

    #[test]
    fn turn_checkpoint_bar_renders_rewind_and_fork_actions_and_truncates_on_rewind()
    -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(960.0), Points(900.0)),
            ..EngineConfig::new(Root::of::<CheckpointTestApp>())
        })
        .expect("checkpoint fixture");

        app.wait_for("id:turn-checkpoint-run_cp_1")?;
        app.wait_for("id:checkpoint-rewind-files-run_cp_1")?;
        app.wait_for("id:checkpoint-rewind-chat-run_cp_1")?;
        app.wait_for("id:checkpoint-fork-run_cp_1")?;
        assert!(app.screen().shows("检查点二回答"));

        app.press("id:checkpoint-rewind-chat-run_cp_1")?;
        assert!(app.screen().shows("检查点一回答"));
        assert!(!app.screen().shows("检查点二回答"));
        Ok(())
    }

    #[component]
    fn WaveDSplitAndExternalTestApp() -> impl IntoElement {
        let mut state = DesktopAppState::new_connected_demo();
        state.open_main_chat();
        state.open_in_secondary_pane(LaneId::from("th_harbor_sched"));
        let store = AppStore::from_state(state);
        provide_context(store);
        view()
            .flex_1()
            .flex_row()
            .child(crate::views::main_chat::main_chat_view(store))
            .child(when(
                move || store.read(|app| app.secondary_lane.is_some()),
                move || secondary_split_pane_view(store),
            ))
            .child(when(
                move || store.read(|app| app.external_sessions_open),
                move || external_sessions_modal(store),
            ))
    }

    #[test]
    fn wave_d_split_pane_sends_reply_swaps_and_closes_cleanly() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(1280.0), Points(900.0)),
            ..EngineConfig::new(Root::of::<WaveDSplitAndExternalTestApp>())
        })
        .expect("wave d split fixture");

        app.wait_for("id:secondary-split-pane")?;
        app.wait_for("id:split-pane-title")?;
        assert!(app.screen().shows("修复夜班跨日排班冲突"));

        app.type_text("id:split-pane-input", "右侧分屏跟进")?;
        app.press("id:split-pane-send-btn")?;
        app.wait_for("text:右侧分屏跟进")?;

        app.press("id:split-pane-close-btn")?;
        assert!(!app.screen().matches("id:secondary-split-pane")?);
        Ok(())
    }
}
