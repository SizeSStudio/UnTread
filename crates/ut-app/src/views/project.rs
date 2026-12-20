//! Project route, faithful to Direction A v8 (`renderProjectDossier` / `renderThreadWorkbench`):
//!
//! - **Dossier**: one calm 840pt column — `项目定义` (editable), `当前判断` with the amber pending
//!   outbox strip, the day-grouped `事件时间线` with `全部 | 卡点 | 决定与推进` pills, and a floating
//!   composer whose intent is `派活开线程` or `记一笔决定`.
//! - **Thread workbench**: one 48pt `<项目> / <线程>` header (branch chip, `停止`, `活页`), then the
//!   thread stream and the composer whose bar carries the thread's controls.
//!
//! The old `档案 | 线程 | 发件箱 | 动作` tab bar is gone: outbox review lives in the `活页`, actions
//! in a compact header strip, and threads in the sidebar.

use nsh_core::{element::PasteEvent, keymap::When, platform::Os, prelude::*};
use ut_client::app_state::{
    DesktopAppState, DesktopRoute, DossierComposerMode, InspectorState, NOTE_CATEGORIES,
    ProjectMode, ProjectTimelineFilter, TimelineDayGroup, UNGROUPED_PROJECT_LABEL, civil_from_days,
    event_category_slug, event_distinct_summary, event_headline, format_channel, format_clock,
    format_event_category, format_event_source, format_identity, format_outbox_status,
    format_patrol_status, format_role_name, local_day, progress_sync_prompt,
};
use ut_protocol::api::types::ProjectId;
use ut_protocol::api::views::{
    ActionView, Identity, OutboxStatus, OutboxView, PatrolStatus, ProjectAutomationStatus,
    ProjectAutomationView, ProjectEventCategory, ProjectEventView, ProjectStatusSnapshot,
    ProjectView, ProjectViewEntry, ProjectViewKind, ThreadStatus, ThreadView,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    composer::{glass_capsule, multiline_field},
    controls::{
        ButtonTone, MenuOption, accent_row, action_button, autofocus_text_field, clickable_row,
        danger_button, eyebrow_text, filter_pill, focused_ime_input_field, hinted_row, icon_button,
        icon_label_button, menu_select, pill_badge, quiet_button, section_heading, status_dot,
    },
    icons::{Icon, icon},
    markdown::streaming_markdown_view,
};
use crate::views::assist::{assist_buttons, assist_popovers, mention_chips};
use crate::views::thread::{cli_escape_menu, inspector_toggle_button, thread_workspace_view};

/// Group picker values: an existing group, none, or "make a new one".
const GROUP_VALUE_PREFIX: &str = "group:";
const GROUP_VALUE_NONE: &str = "none";
const GROUP_VALUE_NEW: &str = "new";

const FOLIO_MAX_W: f32 = 840.0;

// ---------------------------------------------------------------- Shared helpers

fn health_color(signal: ut_client::app_state::ProjectSignal) -> AdaptiveColor {
    use ut_client::app_state::ProjectSignal;
    match signal {
        ProjectSignal::Danger => ui::status_danger_color(),
        ProjectSignal::Attention => ui::status_pending_color(),
        ProjectSignal::Running => ui::status_online_color(),
        ProjectSignal::Idle => ui::muted_fg(),
    }
}

fn group_label(p: &ProjectView) -> String {
    p.group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNGROUPED_PROJECT_LABEL)
        .to_owned()
}

/// Header bar shared by dossier and thread workbench (`dir-a-header`).
fn header_bar(left: impl IntoElement, right: impl IntoElement) -> impl IntoElement {
    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    view()
        .test_id("route-header")
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_between()
        .style_when(is_mobile, |s| {
            s.flex_wrap().gap_2().px_3().py_1p5().min_h(px(44.0))
        })
        .style_when(!is_mobile, |s| s.gap_3().px_5().h(px(48.0)))
        .flex_shrink_0()
        .border_b_1()
        .border_color(ui::border_color)
        .bg(ui::surface_bg)
        .child(left)
        .child(right)
}

fn crumb_sep() -> impl IntoElement {
    text("/").text_xs().text_color(ui::muted_fg)
}

fn action_confirm_banner(store: AppStore) -> impl IntoElement {
    when(
        move || {
            store.read(|app| {
                app.active_project_id().is_some_and(|pid| {
                    app.confirming_action
                        .as_ref()
                        .is_some_and(|(p, _)| p == &pid)
                })
            })
        },
        move || {
            view()
                .mx_5()
                .mt_3()
                .p_3()
                .gap_2()
                .rounded(ui::radius)
                .border_1()
                .border_color(ui::status_pending_color)
                .bg(ui::status_pending_soft)
                .child(
                    text(move || {
                        store.read(|app| {
                            let title = app
                                .active_project()
                                .and_then(|p| {
                                    app.confirming_action.as_ref().and_then(|(_, action_id)| {
                                        p.actions.iter().find(|a| &a.id == action_id)
                                    })
                                })
                                .map(|a| a.title.as_str())
                                .unwrap_or("这项动作");
                            SharedString::from(format!(
                                "确认执行「{title}」？将在目标节点上运行并记录输出到新线程。"
                            ))
                        })
                    })
                    .test_id("action-confirm-prompt")
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ui::fg),
                )
                .child(
                    view()
                        .flex_row()
                        .gap_2()
                        .child(action_button(
                            "action-confirm-btn",
                            "确认执行",
                            true,
                            || false,
                            move || store.confirm_pending_action(),
                        ))
                        .child(action_button(
                            "action-cancel-btn",
                            "取消",
                            false,
                            || false,
                            move || store.cancel_pending_action(),
                        )),
                )
        },
    )
}

// ---------------------------------------------------------------- Dossier header

fn dossier_header(store: AppStore) -> impl IntoElement {
    let patrolling = computed(move || {
        store.read(|app| {
            app.active_project()
                .is_some_and(|p| p.patrol.status == PatrolStatus::Running)
        })
    });
    let pinned = computed(move || store.read(|app| app.active_project().is_some_and(|p| p.pinned)));
    let actions = computed(move || {
        store.read(|app| {
            app.active_project()
                .map(|p| p.actions.clone())
                .unwrap_or_default()
        })
    });
    let left = view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(text("项目").text_xs().text_color(ui::muted_fg))
        .child(crumb_sep())
        .child(
            text(move || {
                store.read(|app| {
                    SharedString::from(app.active_project().map(group_label).unwrap_or_default())
                })
            })
            .test_id("dossier-crumb-group")
            .text_xs()
            .text_color(ui::muted_fg),
        );
    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    let right = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .max_w(relative(1.0))
        .min_w(px(0.0))
        .style_when(is_mobile, |s| s.w_full())
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_0p5()
                .max_w(relative(1.0))
                .min_w(px(0.0))
                .child(each(
                    actions,
                    |a: &ActionView| a.id.0.clone(),
                    move |act, _| {
                        let act_id = act.get_untracked().id;
                        let btn_id = format!("action-run-{}", act_id.0);
                        icon_label_button(
                            &btn_id,
                            Icon::Play,
                            move || {
                                act.with(|a| {
                                    SharedString::from(if a.confirm {
                                        format!("{}…", a.title)
                                    } else {
                                        a.title.clone()
                                    })
                                })
                            },
                            "",
                            ButtonTone::Quiet,
                            || false,
                            move || store.read(|app| app.is_unpaired()),
                            move || {
                                if let Some(pid) =
                                    store.read_untracked(|app| app.active_project_id())
                                {
                                    store.request_action(pid, act_id.clone());
                                }
                            },
                        )
                    },
                )),
        )
        .child(when(
            move || actions.with(|a| !a.is_empty()),
            || view().w(px(1.0)).h(px(16.0)).mx_1().bg(ui::border_color),
        ))
        .child(icon_label_button(
            "project-pin-btn",
            Icon::Pin,
            move || SharedString::from(if pinned.get() { "已置顶" } else { "置顶" }),
            "置顶项目（仅看活跃时仍会显示）",
            ButtonTone::Quiet,
            move || pinned.get(),
            move || store.read(|app| app.is_unpaired()),
            move || {
                if let Some(pid) = store.read_untracked(|app| app.active_project_id()) {
                    store.set_project_pinned(pid, !pinned.get_untracked());
                }
            },
        ))
        .child(icon_label_button(
            "patrol-now-btn",
            Icon::Refresh,
            move || {
                SharedString::from(if patrolling.get() {
                    "巡检中…"
                } else {
                    "巡检"
                })
            },
            "检查项目来源，更新当前判断",
            ButtonTone::Quiet,
            || false,
            move || patrolling.get() || store.read(|app| app.is_unpaired()),
            move || {
                if let Some(pid) = store.read_untracked(|app| app.active_project_id()) {
                    store.trigger_patrol(pid);
                }
            },
        ))
        // Not a blank thread: the composer below switches to `派活开线程` and takes the focus,
        // and the thread is named after the task typed there.
        .child(icon_label_button(
            "new-thread-btn",
            Icon::Plus,
            "新线程",
            "先写要派的活，发出时开线程",
            ButtonTone::Quiet,
            || false,
            move || store.read(|app| app.is_unpaired()),
            move || store.start_thread_intent(None),
        ))
        // `活页` on the dossier: the project's files and artifacts.
        .child(icon_label_button(
            "dossier-inspector-toggle",
            Icon::Panel,
            "活页",
            "浏览项目文件与产物（⌘\\ 收起）",
            ButtonTone::Quiet,
            move || {
                store.read(|app| {
                    matches!(
                        app.inspector,
                        Some(ut_client::app_state::InspectorState::ThreadArtifact(
                            ut_client::app_state::ThreadArtifactTab::Files
                        ))
                    )
                })
            },
            || false,
            move || {
                let open = store.read_untracked(|app| {
                    matches!(
                        app.inspector,
                        Some(ut_client::app_state::InspectorState::ThreadArtifact(
                            ut_client::app_state::ThreadArtifactTab::Files
                        ))
                    )
                });
                if open {
                    store.close_inspector();
                } else {
                    store.open_files_inspector();
                }
            },
        ))
        .child(when(
            move || store.read(|app| app.inspector.is_some()),
            move || {
                quiet_button(
                    "dossier-close-inspector-btn",
                    "收起活页",
                    || false,
                    || false,
                    move || store.close_inspector(),
                )
            },
        ));
    header_bar(left, right)
}

// ---------------------------------------------------------------- Section 1 · 项目定义

fn status_time(ts: i64, offset: i32) -> String {
    let (y, m, d) = civil_from_days(local_day(ts, offset));
    format!("{y}-{m:02}-{d:02} {}", format_clock(ts, offset))
}

fn definition_section(store: AppStore) -> impl IntoElement {
    let editing = signal(false);
    let collapsed = signal(false);
    let draft = signal(String::new());
    let editing_group = signal(false);
    let group_draft = signal(String::new());
    let show_archived = signal(false);
    // Project switches can reuse the same mounted dossier.
    let archive_target = signal(None::<ProjectId>);
    let project_id = computed(move || store.read(DesktopAppState::active_project_id));
    effect(move || {
        let _ = project_id.get();
        archive_target.set(None);
    });

    let archived_threads = computed(move || {
        store.read(|app| {
            app.active_project_id()
                .map(|pid| {
                    app.session
                        .store
                        .archived_threads_for_project(&pid)
                        .into_iter()
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });

    let summary = computed(move || {
        store.read(|app| {
            app.active_project()
                .and_then(|p| p.summary.clone())
                .filter(|s| !s.trim().is_empty())
        })
    });

    let eyebrow = view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .flex_1()
                .min_w(px(0.0))
                .items_center()
                .gap_1p5()
                .child(status_dot(move || {
                    store.read(|app| {
                        app.active_project()
                            .map(|p| health_color(app.project_health_label(p).1))
                            .unwrap_or_else(ui::muted_fg)
                    })
                }))
                .child(
                    text(move || {
                        store.read(|app| {
                            app.active_project()
                                .map(|p| {
                                    SharedString::from(format!(
                                        "业务状态 · {}",
                                        app.project_health_label(p).0
                                    ))
                                })
                                .unwrap_or_default()
                        })
                    })
                    .test_id("dossier-health")
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || {
                        store.read(|app| {
                            app.active_project()
                                .map(|p| health_color(app.project_health_label(p).1))
                                .unwrap_or_else(ui::muted_fg)
                        })
                    }),
                )
                .child(
                    text(move || {
                        store.read(|app| {
                            let Some(p) = app.active_project() else {
                                return SharedString::default();
                            };
                            let time = p
                                .patrol
                                .last_at
                                .map(|ts| {
                                    format!(
                                        " · {}",
                                        status_time(ts, app.timeline_utc_offset_minutes)
                                    )
                                })
                                .unwrap_or_default();
                            let config = if p.config.error.is_some() {
                                " · 配置异常"
                            } else {
                                ""
                            };
                            SharedString::from(format!(
                                "系统巡检 · {}{time}{config}",
                                format_patrol_status(p.patrol.status)
                            ))
                        })
                    })
                    .test_id("dossier-patrol-status")
                    .text_xs()
                    .tabular_nums()
                    .text_color(ui::muted_fg),
                )
                .child(
                    text(move || {
                        store.read(|app| {
                            let time = app
                                .active_project()
                                .and_then(|p| {
                                    p.last_successful_status_at.or_else(|| {
                                        app.session
                                            .store
                                            .status_pages
                                            .get(&p.id)
                                            .filter(|page| {
                                                current_patrol_page(p, page.generated_at)
                                            })
                                            .map(|page| page.generated_at)
                                    })
                                })
                                .map(|ts| status_time(ts, app.timeline_utc_offset_minutes))
                                .unwrap_or_else(|| "暂无记录".into());
                            SharedString::from(format!("最近成功状态页 · {time}"))
                        })
                    })
                    .test_id("dossier-last-success")
                    .text_xs()
                    .tabular_nums()
                    .text_color(ui::muted_fg),
                ),
        )
        .child(when(
            move || !editing.get(),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(action_button(
                        "dossier-def-collapse-btn",
                        move || {
                            SharedString::from(if collapsed.get() {
                                "展开背景"
                            } else {
                                "收起背景"
                            })
                        },
                        false,
                        || false,
                        move || collapsed.update(|c| *c = !*c),
                    ))
                    .child(action_button(
                        "dossier-def-edit-btn",
                        "编辑",
                        false,
                        move || store.read(|app| app.is_unpaired()),
                        move || {
                            draft.set(summary.get_untracked().unwrap_or_default());
                            collapsed.set(false);
                            editing.set(true);
                        },
                    ))
            },
        ));

    let title = text(move || {
        store.read(|app| {
            app.active_project()
                .map(|p| SharedString::from(p.name.clone()))
                .unwrap_or_else(|| SharedString::from("项目"))
        })
    })
    .test_id("route-title")
    .text_2xl()
    .font_weight(FontWeight::BOLD)
    .text_color(ui::fg);

    // Inline metadata: group (editable), threads, default role, bound directories & sources.
    let meta = view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap_1p5()
        .child(menu_select(
            "project-group-select",
            "项目分组",
            move || {
                store.read(|app| {
                    SharedString::from(format!(
                        "分组 · {}",
                        app.active_project().map(group_label).unwrap_or_default()
                    ))
                })
            },
            148.0,
            move || {
                store.read(|app| {
                    let mut options: Vec<MenuOption> = app
                        .project_group_names()
                        .into_iter()
                        .map(|g| {
                            MenuOption::new(format!("{GROUP_VALUE_PREFIX}{g}"), g).group("分组")
                        })
                        .collect();
                    options.push(
                        MenuOption::new(GROUP_VALUE_NONE, UNGROUPED_PROJECT_LABEL).group("分组"),
                    );
                    options.push(MenuOption::new(GROUP_VALUE_NEW, "新建分组…").group("新建"));
                    options
                })
            },
            move || {
                store.read(|app| {
                    Some(
                        match app
                            .active_project()
                            .and_then(|p| p.group.as_deref())
                            .map(str::trim)
                            .filter(|g| !g.is_empty())
                        {
                            Some(g) => format!("{GROUP_VALUE_PREFIX}{g}"),
                            None => GROUP_VALUE_NONE.to_owned(),
                        },
                    )
                })
            },
            move || store.read(|app| app.is_unpaired()),
            move |v: &str| {
                let Some(pid) = store.read_untracked(|app| app.active_project_id()) else {
                    return;
                };
                if v == GROUP_VALUE_NEW {
                    group_draft.set(String::new());
                    editing_group.set(true);
                } else if v == GROUP_VALUE_NONE {
                    store.set_project_group(pid, None);
                } else if let Some(g) = v.strip_prefix(GROUP_VALUE_PREFIX) {
                    store.set_project_group(pid, Some(g.to_owned()));
                }
            },
        ))
        .child(when(
            move || editing_group.get(),
            move || {
                let group_ref = element_ref();
                let commit = move |v: String| {
                    let trimmed = v.trim().to_owned();
                    if !trimmed.is_empty()
                        && let Some(pid) = store.read_untracked(|app| app.active_project_id())
                    {
                        store.set_project_group(pid, Some(trimmed));
                    }
                    editing_group.set(false);
                };
                view()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .w(px(240.0))
                    .child(focused_ime_input_field(
                        "project-group-input",
                        "新分组名",
                        group_ref,
                        || false,
                        move || group_draft.get(),
                        move |v| group_draft.set(v.to_owned()),
                        move |v| commit(v.to_owned()),
                    ))
                    .child(action_button(
                        "project-group-save-btn",
                        "保存",
                        false,
                        || false,
                        move || commit(group_draft.get_untracked()),
                    ))
                    .child(icon_button(
                        "project-group-cancel-btn",
                        Icon::Close,
                        "取消",
                        || false,
                        || false,
                        move || editing_group.set(false),
                    ))
            },
        ))
        .child(
            text(move || {
                store.read(|app| {
                    let Some(p) = app.active_project() else {
                        return SharedString::default();
                    };
                    let threads = app.session.store.threads_for_project(&p.id).len();
                    SharedString::from(format!(
                        "{threads} 条线程 · 默认角色 {}",
                        format_role_name(p.default_role)
                    ))
                })
            })
            .test_id("dossier-meta-threads")
            .text_xs()
            .tabular_nums()
            .text_color(ui::muted_fg),
        )
        .child(when(
            move || archived_threads.with(|list| !list.is_empty()),
            move || {
                quiet_button(
                    "dossier-archived-toggle",
                    move || {
                        let n = archived_threads.with(Vec::len);
                        SharedString::from(if show_archived.get() {
                            format!("收起已归档 {n}")
                        } else {
                            format!("已归档 {n}")
                        })
                    },
                    move || show_archived.get(),
                    || false,
                    move || show_archived.set(!show_archived.get_untracked()),
                )
            },
        ))
        .child(action_button(
            "project-archive-btn",
            "归档项目",
            false,
            move || {
                archive_target.with(Option::is_some)
                    || store.read(|app| app.is_unpaired() || app.active_project().is_none())
            },
            move || archive_target.set(project_id.get_untracked()),
        ))
        // Bound directories open in Finder; read sources stay plain labels.
        .child(each(
            computed(move || {
                store.read(|app| {
                    app.active_project()
                        .map(|p| p.dirs.iter().map(|d| d.path.clone()).collect::<Vec<_>>())
                        .unwrap_or_default()
                })
            }),
            |s: &String| s.clone(),
            move |dir, idx| {
                let tid = format!("dossier-dir-{}", idx.get_untracked());
                dir_chip(store, &tid, dir)
            },
        ))
        .child(each(
            computed(move || {
                store.read(|app| {
                    app.active_project()
                        .map(|p| {
                            p.sources
                                .iter()
                                .map(|s| s.display.clone())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                })
            }),
            |s: &String| s.clone(),
            |src, _| pill_badge(move || SharedString::from(src.get()), false),
        ));

    let prose = view()
        .gap_2()
        .child(when(
            move || !editing.get() && !collapsed.get(),
            move || {
                view()
                    .child(when(
                        move || summary.with(Option::is_some),
                        move || {
                            text(move || SharedString::from(summary.get().unwrap_or_default()))
                                .test_id("dossier-def-prose")
                                .text_sm()
                                .line_height(px(23.0))
                                .text_color(ui::fg)
                        },
                    ))
                    .child(when(
                        move || summary.with(Option::is_none),
                        || {
                            text("还没有项目定义。点「编辑」写下背景和边界，巡检和派活时会参考这些信息。")
                                .test_id("dossier-def-empty")
                                .text_sm()
                                .text_color(ui::muted_fg)
                        },
                    ))
            },
        ))
        .child(when(
            move || editing.get(),
            move || {
                // Bound only while editing: Esc leaves the edit without saving.
                on_key_with(
                    "escape",
                    KeyOptions {
                        when: When::Always,
                        ..Default::default()
                    },
                    move |_| editing.set(false),
                );
                view()
                    .gap_2()
                    .child(autofocus_text_field(
                        "dossier-def-editor",
                        "背景、目标与边界…（Esc 取消）",
                        true,
                        move || draft.get(),
                        move |v| draft.set(v.to_owned()),
                    ))
                    .child(
                        view()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(action_button(
                                "dossier-def-cancel-btn",
                                "取消",
                                false,
                                || false,
                                move || editing.set(false),
                            ))
                            .child(action_button(
                                "dossier-def-save-btn",
                                "保存项目定义",
                                true,
                                move || store.read(|app| app.is_unpaired()),
                                move || {
                                    if let Some(pid) =
                                        store.read_untracked(|app| app.active_project_id())
                                    {
                                        store.save_project_definition(pid, draft.get_untracked());
                                    }
                                    editing.set(false);
                                },
                            )),
                    )
            },
        ));

    let archived_panel = when(
        move || show_archived.get() && archived_threads.with(|list| !list.is_empty()),
        move || {
            view()
                .test_id("dossier-archived-list")
                .p_2p5()
                .gap_1()
                .rounded(ui::radius)
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(each(
                    archived_threads,
                    |t: &ThreadView| t.id.0.clone(),
                    move |th, _| {
                        let lane_open = th.get_untracked().id.clone();
                        let lane_restore = lane_open.clone();
                        let row_id = format!("dossier-archived-thread-{}", lane_open.0);
                        let restore_id = format!("dossier-unarchive-{}", lane_open.0);
                        view()
                            .test_id(&row_id)
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .py_0p5()
                            .child(
                                view()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .role(AccessibilityRole::Button)
                                    .label("打开已归档线程")
                                    .min_h(px(32.0))
                                    .justify_center()
                                    .on_press(move || store.select_thread(lane_open.clone()))
                                    .child(
                                        text(move || {
                                            th.with(|t| {
                                                SharedString::from(
                                                    t.title
                                                        .clone()
                                                        .unwrap_or_else(|| t.id.0.clone()),
                                                )
                                            })
                                        })
                                        .text_xs()
                                        .number_of_lines(1)
                                        .text_color(ui::muted_fg),
                                    ),
                            )
                            .child(action_button(
                                &restore_id,
                                "恢复",
                                false,
                                move || store.read(|app| app.is_unpaired()),
                                move || store.set_thread_archived(lane_restore.clone(), false),
                            ))
                    },
                ))
        },
    );

    view()
        .test_id("dossier-definition")
        .gap_4()
        .pb_6()
        .border_b_1()
        .border_color(ui::border_color)
        .child(eyebrow)
        .child(title)
        .child(meta)
        .child(when(
            move || archive_target.with(Option::is_some),
            move || {
                view()
                    .test_id("project-archive-confirm-bar")
                    .gap_2()
                    .p_3()
                    .rounded(ui::radius)
                    .border_1()
                    .border_color(ui::border_color)
                    .bg(ui::card_bg)
                    .child(
                        text("归档后项目将从侧栏隐藏，随时可在「设置 → 已归档」恢复。")
                            .text_sm()
                            .line_height(px(22.0))
                            .text_color(ui::fg),
                    )
                    .child(
                        view()
                            .flex_row()
                            .gap_2()
                            .child(action_button(
                                "project-archive-confirm-btn",
                                "确认归档",
                                true,
                                move || store.read(|app| app.is_unpaired()),
                                move || {
                                    let target = archive_target.get_untracked();
                                    archive_target.set(None);
                                    if let Some(pid) = target
                                        && store.read_untracked(|app| app.active_project_id())
                                            == Some(pid.clone())
                                    {
                                        store.archive_project(pid, true);
                                    }
                                },
                            ))
                            .child(action_button(
                                "project-archive-cancel-btn",
                                "取消",
                                false,
                                || false,
                                move || archive_target.set(None),
                            )),
                    )
            },
        ))
        .child(archived_panel)
        .child(prose)
}

// ---------------------------------------------------------------- Section 1.5 · 运行机制

fn automation_status_color(status: ProjectAutomationStatus) -> AdaptiveColor {
    match status {
        ProjectAutomationStatus::Running => ui::status_pending_color(),
        ProjectAutomationStatus::Active => ui::status_online_color(),
        ProjectAutomationStatus::Paused | ProjectAutomationStatus::Other => ui::muted_fg(),
        ProjectAutomationStatus::Failing => ui::status_danger_color(),
    }
}

fn automation_status_badge(status: ProjectAutomationStatus) -> Option<&'static str> {
    match status {
        ProjectAutomationStatus::Running => Some("运行中"),
        ProjectAutomationStatus::Paused => Some("已暂停"),
        ProjectAutomationStatus::Failing => Some("异常"),
        ProjectAutomationStatus::Active | ProjectAutomationStatus::Other => None,
    }
}

fn automation_row(
    store: AppStore,
    auto_sig: ReadSignal<ProjectAutomationView>,
) -> impl IntoElement {
    let initial = auto_sig.get_untracked();
    let auto_id = initial.id;
    let row_tid = format!("dossier-auto-{auto_id}");
    let run_tid = format!("auto-run-{auto_id}");
    let toggle_tid = format!("auto-toggle-{auto_id}");
    let log_tid = format!("auto-log-{auto_id}");
    let run_id = auto_id.clone();
    let toggle_id = auto_id;

    view()
        .test_id(&row_tid)
        .flex_row()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .py_3()
        .border_b_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap_1p5()
                        .child(status_dot(move || {
                            auto_sig.with(|a| automation_status_color(a.status))
                        }))
                        .child(
                            text(move || auto_sig.with(|a| SharedString::from(a.title.clone())))
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::fg),
                        )
                        .child(pill_badge(
                            move || auto_sig.with(|a| SharedString::from(a.cadence.clone())),
                            false,
                        ))
                        .child(when(
                            move || auto_sig.with(|a| automation_status_badge(a.status).is_some()),
                            move || {
                                view()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(999.0))
                                    .bg(move || {
                                        auto_sig.with(|a| match a.status {
                                            ProjectAutomationStatus::Failing => {
                                                ui::status_danger_soft()
                                            }
                                            ProjectAutomationStatus::Running => {
                                                ui::status_pending_soft()
                                            }
                                            _ => ui::muted_bg(),
                                        })
                                    })
                                    .child(
                                        text(move || {
                                            auto_sig.with(|a| {
                                                SharedString::from(
                                                    automation_status_badge(a.status).unwrap_or(""),
                                                )
                                            })
                                        })
                                        .text_xs()
                                        .text_color(
                                            move || {
                                                auto_sig.with(|a| automation_status_color(a.status))
                                            },
                                        ),
                                    )
                            },
                        )),
                )
                .child(
                    text(move || {
                        let offset = store.read(|app| app.timeline_utc_offset_minutes);
                        auto_sig.with(|a| {
                            let mut parts: Vec<String> = Vec::new();
                            if let Some(ts) = a.last_at {
                                parts.push(format!("上次 {}", format_clock(ts, offset)));
                            }
                            if let Some(summary) = a
                                .last_summary
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                parts.push(summary.to_owned());
                            } else if let Some(desc) = a
                                .description
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                parts.push(desc.to_owned());
                            }
                            if parts.is_empty() {
                                SharedString::from("尚未运行")
                            } else {
                                SharedString::from(parts.join(" · "))
                            }
                        })
                    })
                    .text_xs()
                    .tabular_nums()
                    .number_of_lines(1)
                    .text_color(ui::muted_fg),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_1()
                .flex_shrink_0()
                .child(when(
                    move || auto_sig.with(|a| a.controllable),
                    move || {
                        let run_id_btn = run_id.clone();
                        let toggle_id_btn = toggle_id.clone();
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(action_button(
                                &run_tid,
                                "立即运行",
                                false,
                                move || {
                                    store.read(|app| app.is_unpaired())
                                        || auto_sig
                                            .with(|a| a.status == ProjectAutomationStatus::Running)
                                },
                                move || {
                                    if let Some(pid) =
                                        store.read_untracked(|app| app.active_project_id())
                                    {
                                        store.run_project_automation(pid, run_id_btn.clone());
                                    }
                                },
                            ))
                            .child(action_button(
                                &toggle_tid,
                                move || {
                                    auto_sig.with(|a| {
                                        SharedString::from(
                                            if a.status == ProjectAutomationStatus::Paused {
                                                "恢复"
                                            } else {
                                                "暂停"
                                            },
                                        )
                                    })
                                },
                                false,
                                move || store.read(|app| app.is_unpaired()),
                                move || {
                                    let resume = auto_sig.with_untracked(|a| {
                                        a.status == ProjectAutomationStatus::Paused
                                    });
                                    if let Some(pid) =
                                        store.read_untracked(|app| app.active_project_id())
                                    {
                                        store.toggle_project_automation(
                                            pid,
                                            toggle_id_btn.clone(),
                                            resume,
                                        );
                                    }
                                },
                            ))
                    },
                ))
                .child(when(
                    move || auto_sig.with(|a| a.log_path.is_some()),
                    move || {
                        action_button(
                            &log_tid,
                            "日志",
                            false,
                            || false,
                            move || {
                                if let Some(path) = auto_sig.with_untracked(|a| a.log_path.clone())
                                {
                                    store.open_file_preview(path);
                                }
                            },
                        )
                    },
                )),
        )
}

fn automations_section(store: AppStore) -> impl IntoElement {
    let automations = computed(move || {
        store.read(|app| {
            app.active_project()
                .map(|p| p.automations.clone())
                .unwrap_or_default()
        })
    });
    when(
        move || automations.with(|list| !list.is_empty()),
        move || {
            view()
                .test_id("dossier-automations")
                .gap_2p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(section_heading("运行机制"))
                        .child(
                            text(move || {
                                automations.with(|list| {
                                    let active = list
                                        .iter()
                                        .filter(|a| {
                                            matches!(
                                                a.status,
                                                ProjectAutomationStatus::Active
                                                    | ProjectAutomationStatus::Running
                                            )
                                        })
                                        .count();
                                    SharedString::from(format!("{active}/{} 运行中", list.len()))
                                })
                            })
                            .text_xs()
                            .tabular_nums()
                            .text_color(ui::muted_fg),
                        ),
                )
                .child(
                    view()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::surface_bg)
                        .overflow_hidden()
                        .child(each(
                            automations,
                            |a: &ProjectAutomationView| a.id.clone(),
                            move |auto_sig, _| automation_row(store, auto_sig),
                        )),
                )
        },
    )
}

// ---------------------------------------------------------------- Declared project views (Issue #464)

/// Status of one declared view entry, as the dossier card shows it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewEntryState {
    /// `html_file` present on the hub.
    Ready,
    /// `html_file` not generated yet (hub resolved no path).
    Missing,
    /// `loopback_app` answered its last probe.
    Online,
    /// `loopback_app` probed and down.
    Offline,
    /// `loopback_app` never probed / probe in flight.
    Unchecked,
}

impl ViewEntryState {
    fn of(app: &DesktopAppState, project_id: &ProjectId, entry: &ProjectViewEntry) -> Self {
        match entry.kind {
            ProjectViewKind::HtmlFile if entry.resolved_path.is_some() => Self::Ready,
            ProjectViewKind::HtmlFile => Self::Missing,
            ProjectViewKind::LoopbackApp => {
                match app
                    .project_view_health
                    .get(&(project_id.clone(), entry.id.clone()))
                {
                    Some(h) if h.online => Self::Online,
                    Some(_) => Self::Offline,
                    None => Self::Unchecked,
                }
            }
        }
    }

    fn color(self) -> AdaptiveColor {
        match self {
            Self::Ready | Self::Online => ui::status_online_color(),
            Self::Missing | Self::Offline | Self::Unchecked => ui::muted_fg(),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Ready => "",
            Self::Missing => "未生成",
            Self::Online => "在线",
            Self::Offline => "未启动",
            Self::Unchecked => "待检测",
        }
    }
}

fn view_kind_tag(kind: ProjectViewKind) -> &'static str {
    match kind {
        ProjectViewKind::HtmlFile => "页面",
        ProjectViewKind::LoopbackApp => "本地应用",
    }
}

fn project_view_card(store: AppStore, entry: ReadSignal<ProjectViewEntry>) -> impl IntoElement {
    let view_id = entry.get_untracked().id;
    let tid = format!("dossier-view-{view_id}");
    let id_sel = view_id.clone();
    let id_open = view_id;
    // Reads `entry` and the health map reactively so the dot follows probes and config reloads.
    let state = computed(move || {
        store.read(|app| {
            let Some(pid) = app.active_project_id() else {
                return ViewEntryState::Unchecked;
            };
            entry.with(|e| ViewEntryState::of(app, &pid, e))
        })
    });
    clickable_row(
        &tid,
        move || {
            store.read(|app| {
                matches!(
                    &app.inspector,
                    Some(InspectorState::ProjectView { project_id, view_id })
                        if Some(project_id) == app.active_project_id().as_ref() && view_id == &id_sel
                )
            })
        },
        move || {
            if let Some(pid) = store.read_untracked(|app| app.active_project_id()) {
                store.open_project_view(pid, id_open.clone());
            }
        },
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .py_2p5()
            .border_1()
            .border_color(ui::border_color)
            .rounded(ui::radius)
            .child(status_dot(move || state.get().color()))
            .child(
                text(move || entry.with(|e| SharedString::from(e.title.clone())))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .number_of_lines(1)
                    .text_color(ui::fg),
            )
            .child(pill_badge(
                move || entry.with(|e| SharedString::from(view_kind_tag(e.kind))),
                false,
            ))
            .child(view().flex_1())
            .child(
                text(move || SharedString::from(state.get().label()))
                    .text_xs()
                    .text_color(ui::muted_fg),
            )
            .child(text("打开 →").text_xs().text_color(ui::muted_fg)),
    )
}

/// `项目视图`: the project's declared HTML pages and loopback apps; each opens in the `活页`.
fn project_views_section(store: AppStore) -> impl IntoElement {
    let views = computed(move || {
        store.read(|app| {
            app.active_project()
                .map(|p| p.views.clone())
                .unwrap_or_default()
        })
    });
    when(
        move || views.with(|list| !list.is_empty()),
        move || {
            view()
                .test_id("dossier-views")
                .gap_2p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(section_heading("项目视图"))
                        .child(
                            text(move || {
                                views.with(|l| SharedString::from(format!("{} 个", l.len())))
                            })
                            .text_xs()
                            .tabular_nums()
                            .text_color(ui::muted_fg),
                        ),
                )
                .child(view().gap_1p5().child(each(
                    views,
                    |v: &ProjectViewEntry| v.id.clone(),
                    move |entry, _| project_view_card(store, entry),
                )))
        },
    )
}

// ---------------------------------------------------------------- Section 2 · 当前判断

fn pending_outbox_strip(store: AppStore) -> impl IntoElement {
    let pending = computed(move || {
        store.read(|app| {
            app.active_project_id()
                .map(|pid| {
                    app.pending_outbox_for_project(&pid)
                        .into_iter()
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    when(
        move || pending.with(|l| !l.is_empty()),
        move || {
            view()
                .test_id("dossier-pending-outbox")
                .rounded(ui::radius)
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .overflow_hidden()
                .child(each(
                    pending,
                    |o: &OutboxView| o.id.0.clone(),
                    move |ob_sig, _| {
                        let id = ob_sig.get_untracked().id;
                        let id_sel = id.clone();
                        let id_open = id.clone();
                        let id_del = id.clone();
                        let id_del_dis = id.clone();
                        let tid = format!("dossier-outbox-{}", id.0);
                        let del_tid = format!("dossier-discard-outbox-{}", id.0);
                        view()
                            .flex_row()
                            .items_center()
                            .border_b_1()
                            .border_color(ui::border_color)
                            .child(
                                view().flex_1().min_w(px(0.0)).child(accent_row(
                                    &tid,
                                    move || {
                                        ob_sig.with(|o| {
                                            if matches!(
                                                o.status,
                                                OutboxStatus::Failed | OutboxStatus::Unknown
                                            ) {
                                                ui::status_danger_color()
                                            } else {
                                                ui::status_pending_color()
                                            }
                                        })
                                    },
                                    move || {
                                        store.read(|app| {
                                            matches!(&app.inspector, Some(InspectorState::Outbox(x)) if x == &id_sel)
                                        })
                                    },
                                    move || store.open_outbox_inspector(id_open.clone()),
                                    view()
                                        .flex_1()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap_3()
                                        .px_3()
                                        .py_2p5()
                                        .child(
                                            view()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .gap_0p5()
                                                .child(
                                                    text(move || {
                                                        ob_sig.with(|o| {
                                                            SharedString::from(format!(
                                                                "{} → {}",
                                                                format_channel(o.channel),
                                                                o.target.display
                                                            ))
                                                        })
                                                    })
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .number_of_lines(1)
                                                    .text_color(ui::fg),
                                                )
                                                .child(
                                                    text(move || {
                                                        ob_sig.with(|o| {
                                                            let who = if o.identity == Identity::Owner {
                                                                "待批草稿 · 以我名义"
                                                            } else {
                                                                format_identity(o.identity)
                                                            };
                                                            SharedString::from(format!(
                                                                "{who} · {} · v{}",
                                                                format_outbox_status(o.status),
                                                                o.draft_version
                                                            ))
                                                        })
                                                    })
                                                    .text_xs()
                                                    .tabular_nums()
                                                    .number_of_lines(1)
                                                    .text_color(ui::muted_fg),
                                                ),
                                        )
                                        .child(
                                            text("核对")
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ui::status_pending_color),
                                        ),
                                )),
                            )
                            .child(
                                view().pr_2().child(ui::controls::more_actions(
                                    &format!("dossier-more-{}", id.0),
                                    danger_button(
                                        &del_tid,
                                        "删除待发",
                                        move || !store.read(|app| app.can_discard_outbox(&id_del_dis)),
                                        move || store.discard_outbox(id_del.clone()),
                                    ),
                                )),
                            )
                    },
                ))
        },
    )
}

/// v8's quiet one-click strip under `当前判断` when nothing waits for approval: opens a thread
/// that drafts today's progress sync. The draft lands in `待批`; nothing goes out unapproved.
fn quick_sync_strip(store: AppStore) -> impl IntoElement {
    let show = computed(move || {
        store.read(|app| {
            app.active_project_id()
                .is_some_and(|pid| app.pending_outbox_for_project(&pid).is_empty())
        })
    });
    when(
        move || show.get(),
        move || {
            clickable_row(
                "dossier-quick-sync",
                || false,
                move || {
                    let Some(name) =
                        store.read_untracked(|app| app.active_project().map(|p| p.name.clone()))
                    else {
                        return;
                    };
                    if store.read_untracked(|app| app.is_unpaired()) {
                        return;
                    }
                    store.dispatch_project_thread(progress_sync_prompt(&name));
                },
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_3()
                    .py_2p5()
                    .rounded(ui::radius)
                    .border_1()
                    .border_color(ui::border_color)
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(icon(Icon::Send, 14.0, ui::muted_fg))
                            .child(
                                text(move || {
                                    store.read(|app| {
                                        SharedString::from(format!(
                                            "起草「{}」今日进展同步",
                                            app.active_project()
                                                .map(|p| p.name.as_str())
                                                .unwrap_or("项目")
                                        ))
                                    })
                                })
                                .flex_1()
                                .min_w(px(0.0))
                                .number_of_lines(1)
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::fg),
                            ),
                    )
                    .child(eyebrow_text("一键动作 · 入待批")),
            )
        },
    )
}

/// A bound directory: press shows it in Finder (or the platform's file manager).
fn dir_chip(store: AppStore, test_id: &str, dir: ReadSignal<String>) -> impl IntoElement + use<> {
    hinted_row(
        test_id,
        "在 Finder 中打开",
        move || store.open_project_directory(dir.get_untracked()),
        view()
            .flex_row()
            .items_center()
            .gap_1()
            .px_2()
            .min_h(px(32.0))
            .max_w(relative(1.0))
            .min_w(px(0.0))
            .overflow_hidden()
            .rounded(px(6.0))
            .bg(ui::muted_bg)
            .child(
                view()
                    .flex_shrink_0()
                    .child(icon(Icon::Folder, 12.0, ui::muted_fg)),
            )
            .child(
                text(move || SharedString::from(dir.get()))
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .number_of_lines(1)
                    .text_color(ui::muted_fg),
            ),
    )
}

// Older hubs omit the last-success timestamp. Never present a previous page as this run's verdict.
fn current_patrol_page(p: &ProjectView, generated: i64) -> bool {
    p.patrol.status == PatrolStatus::Ok
        && p.patrol.last_at.is_none_or(|start| generated >= start)
        && p.last_successful_status_at
            .map_or(p.patrol.last_at.is_some(), |end| end == generated)
}

fn patrol_excerpt(markdown: &str) -> Option<String> {
    let line = markdown.lines().map(str::trim).find(|s| {
        !s.is_empty() && !s.starts_with(['#', '|', '`']) && !matches!(*s, "---" | "***")
    })?;
    let mut chars = line.chars().filter(|c| *c != '*');
    let mut excerpt: String = chars.by_ref().take(150).collect();
    if chars.next().is_some() {
        excerpt.push('…');
    }
    Some(format!("全文摘录 · {excerpt}"))
}

fn verdict_section(store: AppStore) -> impl IntoElement {
    let show_full = signal(false);
    let verdict = computed(move || {
        store.read(|app| {
            let Some(p) = app.active_project() else {
                return None;
            };
            p.patrol
                .summary
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    let page = app.session.store.status_pages.get(&p.id)?;
                    current_patrol_page(p, page.generated_at)
                        .then(|| patrol_excerpt(&page.markdown))
                        .flatten()
                })
        })
    });
    let has_page = computed(move || {
        store.read(|app| {
            app.active_project_id()
                .is_some_and(|pid| app.session.store.status_pages.contains_key(&pid))
        })
    });
    // Reference chips: the latest blockers and decisions on the timeline.
    let refs = computed(move || {
        store.read(|app| {
            app.active_project_id()
                .map(|pid| {
                    app.events_for_project(&pid)
                        .iter()
                        .filter(|e| {
                            matches!(
                                e.category,
                                ProjectEventCategory::Blocker | ProjectEventCategory::Decision
                            )
                        })
                        .take(3)
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });

    view()
        .test_id("dossier-verdict")
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(section_heading("当前判断"))
                .child(eyebrow_text("巡检摘要 · 点开卡点查看出处")),
        )
        .child(
            text(move || {
                store.read(|app| {
                    let Some(p) = app.active_project() else {
                        return SharedString::default();
                    };
                    match p.patrol.status {
                        PatrolStatus::Never => "还没巡检过。点右上角「巡检」查看各来源。".into(),
                        PatrolStatus::Running => "巡检中，正在等待本轮结果。".into(),
                        PatrolStatus::Failed => verdict
                            .get()
                            .unwrap_or_else(|| "巡检失败，可在右上角重试。".into())
                            .into(),
                        PatrolStatus::Ok => verdict
                            .get()
                            .unwrap_or_else(|| "巡检已完成，尚未收到本轮摘要。".into())
                            .into(),
                    }
                })
            })
            .test_id("dossier-verdict-prose")
            .text_sm()
            .line_height(px(23.0))
            .text_color(move || {
                if verdict.with(Option::is_some) {
                    ui::fg()
                } else {
                    ui::muted_fg()
                }
            }),
        )
        .child(when(
            move || refs.with(|r| !r.is_empty()),
            move || {
                view().flex_row().flex_wrap().gap_1p5().child(each(
                    refs,
                    |e: &ProjectEventView| e.id.clone(),
                    move |ev, _| {
                        let tid = format!("verdict-ref-{}", ev.get_untracked().id);
                        action_button(
                            &tid,
                            move || {
                                ev.with(|e| {
                                    SharedString::from(format!(
                                        "{} · {} →",
                                        format_event_category(e.category),
                                        e.title
                                    ))
                                })
                            },
                            false,
                            || false,
                            move || store.open_event_inspector(ev.get_untracked()),
                        )
                    },
                ))
            },
        ))
        .child(status_snapshots_strip(store))
        .child(pending_outbox_strip(store))
        .child(quick_sync_strip(store))
        .child(when(
            move || has_page.get(),
            move || {
                view()
                    .gap_2()
                    .items_start()
                    .child(quiet_button(
                        "dossier-patrol-full-toggle",
                        move || {
                            SharedString::from(if show_full.get() {
                                "收起巡检全文"
                            } else {
                                "展开巡检全文"
                            })
                        },
                        move || show_full.get(),
                        || false,
                        move || show_full.update(|v| *v = !*v),
                    ))
                    .child(when(
                        move || show_full.get(),
                        move || {
                            view()
                                .test_id("dossier-patrol-full")
                                .p_4()
                                .rounded(ui::radius)
                                .border_1()
                                .border_color(ui::border_color)
                                .bg(ui::card_bg)
                                .child(
                                    text(move || {
                                        store.read(|app| {
                                            let Some(project) = app.active_project() else {
                                                return SharedString::default();
                                            };
                                            let Some(page) =
                                                app.session.store.status_pages.get(&project.id)
                                            else {
                                                return SharedString::default();
                                            };
                                            let cached = if current_patrol_page(
                                                project,
                                                page.generated_at,
                                            ) {
                                                ""
                                            } else {
                                                " · 缓存版本"
                                            };
                                            SharedString::from(format!(
                                                "本页生成于 {}{cached}",
                                                status_time(
                                                    page.generated_at,
                                                    app.timeline_utc_offset_minutes
                                                )
                                            ))
                                        })
                                    })
                                    .test_id("dossier-page-time")
                                    .text_xs()
                                    .text_color(ui::muted_fg),
                                )
                                .child(streaming_markdown_view(
                                    move || {
                                        store.read(|app| {
                                            app.active_project_id()
                                                .and_then(|pid| {
                                                    app.session.store.status_pages.get(&pid)
                                                })
                                                .map(|p| p.markdown.clone())
                                                .unwrap_or_default()
                                        })
                                    },
                                    || false,
                                ))
                        },
                    ))
            },
        ))
}

fn status_snapshots_strip(store: AppStore) -> impl IntoElement {
    let snapshots = computed(move || {
        store.read(|app| {
            app.active_project_id()
                .map(|pid| app.status_snapshots_for_project(&pid).to_vec())
                .unwrap_or_default()
        })
    });
    when(
        move || snapshots.with(|s| !s.is_empty()),
        move || {
            view()
                .test_id("dossier-status-snapshots")
                .p_3()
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
                        .child(eyebrow_text("工程与现场现状 · 数据快照"))
                        .child(eyebrow_text("查看来源了解详情")),
                )
                .child(view().gap_1p5().child(each(
                    snapshots,
                    |s: &ProjectStatusSnapshot| s.id.clone(),
                    move |snap, _| {
                        let init = snap.get_untracked();
                        let tid = format!("status-snapshot-{}", init.id);
                        let open_tid = format!("status-snapshot-open-{}", init.id);
                        view()
                            .test_id(&tid)
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .py_1()
                            .child(
                                view()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                text(move || {
                                                    snap.with(|s| {
                                                        SharedString::from(s.label.clone())
                                                    })
                                                })
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ui::fg),
                                            )
                                            .child(eyebrow_text(move || {
                                                let offset = store
                                                    .read(|app| app.timeline_utc_offset_minutes);
                                                snap.with(|s| {
                                                    if s.updated_at <= 0 {
                                                        return SharedString::default();
                                                    }
                                                    let (y, m, d) = civil_from_days(local_day(
                                                        s.updated_at,
                                                        offset,
                                                    ));
                                                    SharedString::from(format!(
                                                        "{y:04}-{m:02}-{d:02}"
                                                    ))
                                                })
                                            })),
                                    )
                                    .child(
                                        text(move || {
                                            snap.with(|s| SharedString::from(s.summary.clone()))
                                        })
                                        .text_xs()
                                        .line_height(px(18.0))
                                        .text_color(ui::muted_fg),
                                    ),
                            )
                            .child(when(
                                move || {
                                    snap.with(|s| s.source_path.is_some() || s.source_url.is_some())
                                },
                                move || {
                                    let open_tid = open_tid.clone();
                                    action_button(
                                        &open_tid,
                                        move || {
                                            snap.with(|s| {
                                                if s.source_path.is_some() {
                                                    SharedString::from("查看源文件")
                                                } else {
                                                    SharedString::from("打开原看板")
                                                }
                                            })
                                        },
                                        false,
                                        || false,
                                        move || {
                                            let s = snap.get_untracked();
                                            if let Some(path) = s.source_path {
                                                store.open_file_preview(path);
                                            } else if let Some(url) = s.source_url {
                                                store.open_markdown_link(url, None);
                                            }
                                        },
                                    )
                                },
                            ))
                    },
                )))
        },
    )
}

// ---------------------------------------------------------------- Section 3 · 事件时间线

fn event_category_badge(category: ProjectEventCategory) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .child(status_dot(move || ui::event_category_color(category)))
        .child(
            text(format_event_category(category))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if category == ProjectEventCategory::Blocker {
                        ui::status_pending_color()
                    } else {
                        ui::fg()
                    }
                }),
        )
}

fn timeline_event_row(store: AppStore, ev: ReadSignal<ProjectEventView>) -> impl IntoElement {
    let init = ev.get_untracked();
    let tid = format!("tl-event-{}", init.id);
    let id_sel = init.id.clone();
    let category = init.category;
    clickable_row(
        &tid,
        move || {
            store.read(
                |app| matches!(&app.inspector, Some(InspectorState::Event(e)) if e.id == id_sel),
            )
        },
        move || store.open_event_inspector(ev.get_untracked()),
        view()
            .px_3()
            .py_3()
            .gap_1p5()
            .child(
                text(move || ev.with(|e| SharedString::from(event_headline(e))))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ui::fg),
            )
            .child(when(
                move || ev.with(|e| event_distinct_summary(e).is_some()),
                move || {
                    text(move || {
                        ev.with(|e| {
                            let assignment = if e.project_id.is_some() {
                                ""
                            } else {
                                "归项待确认 · "
                            };
                            SharedString::from(format!(
                                "{assignment}{}",
                                event_distinct_summary(e).unwrap_or_default()
                            ))
                        })
                    })
                    .text_xs()
                    .line_height(px(18.0))
                    .number_of_lines(2)
                    .text_color(move || {
                        if ev.with(|e| e.project_id.is_some()) {
                            ui::muted_fg()
                        } else {
                            ui::status_pending_color()
                        }
                    })
                },
            ))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap_1p5()
                    .child(event_category_badge(category))
                    .child(eyebrow_text(move || {
                        let offset = store.read(|app| app.timeline_utc_offset_minutes);
                        ev.with(|e| {
                            // The badge already names the category; add the source only when
                            // it says something else (`巡检 · patrol` reads `巡检`).
                            let source = format_event_source(&e.source);
                            let archive_tag = if e.source_path.is_some() {
                                " · 源文件"
                            } else {
                                ""
                            };
                            let assignment = if e.project_id.is_some() {
                                ""
                            } else {
                                " · 归项待确认"
                            };
                            SharedString::from(
                                if source.is_empty() || source == format_event_category(e.category)
                                {
                                    format!(
                                        "· {}{archive_tag}{assignment}",
                                        format_clock(e.occurred_at, offset)
                                    )
                                } else {
                                    format!(
                                        "· {source} · {}{archive_tag}{assignment}",
                                        format_clock(e.occurred_at, offset)
                                    )
                                },
                            )
                        })
                    })),
            ),
    )
}

fn timeline_section(store: AppStore) -> impl IntoElement {
    let groups = computed(move || {
        store.read(|app| {
            app.active_project_id()
                .map(|pid| app.timeline_day_groups(&pid))
                .unwrap_or_default()
        })
    });
    let filter = computed(move || store.read(|app| app.timeline_filter));
    let count = computed(move || groups.with(|g| g.iter().map(|d| d.events.len()).sum::<usize>()));

    view()
        .test_id("dossier-timeline")
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap_2()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(section_heading("事件时间线"))
                        .child(eyebrow_text(move || {
                            SharedString::from(count.get().to_string())
                        })),
                )
                .child(view().flex_row().items_center().gap_1p5().children(
                    ProjectTimelineFilter::ALL.into_iter().map(move |f| {
                        filter_pill(
                            f.test_id(),
                            f.label(),
                            move || filter.get() == f,
                            move || store.set_timeline_filter(f),
                        )
                    }),
                )),
        )
        .child(when(
            move || groups.with(Vec::is_empty),
            move || {
                text(move || {
                    store.read(|app| {
                        SharedString::from(if app.timeline_filter == ProjectTimelineFilter::All {
                            "巡检、外发和决定都会出现在这里。点「记一笔决定」添加第一条记录。"
                        } else {
                            "没有符合条件的事件。点「全部」查看完整时间线。"
                        })
                    })
                })
                .test_id("tl-empty")
                .text_sm()
                .text_color(ui::muted_fg)
            },
        ))
        .child(view().gap_1().child(each(
            groups,
            |g: &TimelineDayGroup| g.day,
            move |g_sig, _| {
                let day = g_sig.get_untracked().day;
                let events = computed(move || g_sig.with(|g| g.events.clone()));
                view()
                    .test_id(&format!("tl-day-{day}"))
                    .flex_row()
                    .gap_4()
                    .py_2()
                    .border_t_1()
                    .border_color(ui::border_color)
                    .child(
                        view().w(px(84.0)).flex_shrink_0().pt_2p5().child(
                            text(move || g_sig.with(|g| SharedString::from(g.label.clone())))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .tabular_nums()
                                .text_color(move || {
                                    if g_sig.with(|g| g.label == "今天") {
                                        ui::fg()
                                    } else {
                                        ui::muted_fg()
                                    }
                                }),
                        ),
                    )
                    .child(view().flex_1().min_w(px(0.0)).child(each(
                        events,
                        |e: &ProjectEventView| e.id.clone(),
                        move |ev, _| timeline_event_row(store, ev),
                    )))
            },
        )))
}

// ---------------------------------------------------------------- Floating composer

/// Branch picker value meaning "the directory's current branch".
const BRANCH_CURRENT: &str = "__current__";

fn dossier_composer(store: AppStore) -> impl IntoElement {
    let mode = computed(move || store.read(|app| app.dossier_composer_mode));
    let input_ref = element_ref();
    let submit = move || store.submit_dossier_composer();
    // `+ 新线程`, the sidebar `+` and the popovers ask for the focus; take it once this renders.
    effect(move || {
        if store.dossier_focus_request.get() {
            store.dossier_focus_request.set(false);
            nsh_core::element::after_render(move || input_ref.focus());
        }
    });

    let field = multiline_field(
        "dossier-composer-input",
        move || {
            match mode.get() {
                DossierComposerMode::SpawnThread => "问进展，或派活开一条新线程…",
                DossierComposerMode::RecordNote { .. } => "记一笔今天的决定，会写进时间线…",
            }
            .to_owned()
        },
        move || store.read_composer(|app| app.assist.dossier_draft.clone()),
        move || store.read(|app| app.is_unpaired()),
        input_ref,
        move |v: &str| store.set_dossier_draft(v.to_owned()),
        move |composing: bool, _: &str| store.set_dossier_composition(composing),
        submit,
        |_: &PasteEvent| {},
    );

    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    let mobile_branch_open = signal(false);
    let spawn_mode = move || mode.get() == DossierComposerMode::SpawnThread;
    let left = view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .child(filter_pill(
            "dossier-intent-thread",
            if is_mobile {
                "派活"
            } else {
                "派活开线程"
            },
            move || mode.get() == DossierComposerMode::SpawnThread,
            move || {
                store.set_dossier_composer_mode(DossierComposerMode::SpawnThread);
                if !is_mobile {
                    input_ref.focus();
                }
            },
        ))
        .child(filter_pill(
            "dossier-intent-note",
            if is_mobile {
                "记决定"
            } else {
                "记一笔决定"
            },
            move || matches!(mode.get(), DossierComposerMode::RecordNote { .. }),
            move || {
                if !matches!(mode.get_untracked(), DossierComposerMode::RecordNote { .. }) {
                    store.set_dossier_composer_mode(DossierComposerMode::RecordNote {
                        category: ProjectEventCategory::Decision,
                    });
                }
                if !is_mobile {
                    input_ref.focus();
                }
            },
        ))
        .child(when(
            move || matches!(mode.get(), DossierComposerMode::RecordNote { .. }),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_0p5()
                    .pl_1p5()
                    .ml_0p5()
                    .border_l_1()
                    .border_color(ui::border_color)
                    .children(NOTE_CATEGORIES.into_iter().map(move |c| {
                        let tid = format!("note-cat-{}", event_category_slug(c));
                        quiet_button(
                            &tid,
                            format_event_category(c),
                            move || mode.get() == DossierComposerMode::RecordNote { category: c },
                            || false,
                            move || {
                                store.set_dossier_composer_mode(DossierComposerMode::RecordNote {
                                    category: c,
                                });
                            },
                        )
                    }))
            },
        ))
        .child(when(
            move || is_mobile && spawn_mode(),
            move || {
                quiet_button(
                    "dossier-options-toggle",
                    move || {
                        if mobile_branch_open.get() {
                            SharedString::from("收起")
                        } else {
                            SharedString::from("⎇ 分支")
                        }
                    },
                    move || mobile_branch_open.get(),
                    || false,
                    move || mobile_branch_open.update(|v| *v = !*v),
                )
            },
        ))
        // Where the spawned thread works: its own worktree, and which branch.
        .child(when(
            move || spawn_mode() && (!is_mobile || mobile_branch_open.get()),
            move || {
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .pl_1p5()
                    .ml_0p5()
                    .border_l_1()
                    .border_color(ui::border_color)
                    .child(filter_pill(
                        "dossier-worktree-toggle",
                        "独立 worktree",
                        move || store.read(|app| app.assist.dossier_worktree),
                        move || store.toggle_dossier_worktree(),
                    ))
                    .child(menu_select(
                        "dossier-branch-select",
                        "新线程的分支",
                        move || {
                            store.read(|app| {
                                SharedString::from(match &app.assist.dossier_branch {
                                    Some(b) => format!("⎇ {b}"),
                                    None => "当前分支".to_owned(),
                                })
                            })
                        },
                        120.0,
                        move || {
                            store.read(|app| {
                                let (current, branches) = app.dossier_branches();
                                let mut out = vec![MenuOption::new(
                                    BRANCH_CURRENT,
                                    match current {
                                        Some(c) => format!("当前分支（{c}）"),
                                        None => "当前分支".to_owned(),
                                    },
                                )];
                                out.extend(
                                    branches
                                        .into_iter()
                                        .map(|b| MenuOption::new(b.clone(), b).group("本地分支")),
                                );
                                out
                            })
                        },
                        move || {
                            store.read(|app| {
                                Some(
                                    app.assist
                                        .dossier_branch
                                        .clone()
                                        .unwrap_or_else(|| BRANCH_CURRENT.to_owned()),
                                )
                            })
                        },
                        move || store.read(|app| app.is_unpaired()),
                        move |v: &str| {
                            store.set_dossier_branch((v != BRANCH_CURRENT).then(|| v.to_owned()));
                        },
                    ))
            },
        ))
        .child(when(
            move || !is_mobile,
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(view().w(px(1.0)).h(px(14.0)).mx_0p5().bg(ui::border_color))
                    .child(assist_buttons(store))
            },
        ));

    let right = icon_label_button(
        "dossier-composer-send",
        Icon::Send,
        move || {
            SharedString::from(match mode.get() {
                DossierComposerMode::SpawnThread if is_mobile => "派活",
                DossierComposerMode::SpawnThread => "开线程跟进",
                DossierComposerMode::RecordNote { .. } if is_mobile => "记入",
                DossierComposerMode::RecordNote { .. } => "记入时间线",
            })
        },
        store.read_untracked(|app| app.preferences.send_shortcut.hint()),
        ButtonTone::Primary,
        || false,
        move || {
            store.read_composer(|app| {
                app.is_unpaired()
                    || (app.assist.dossier_draft.trim().is_empty()
                        && app.assist.dossier_mentions.is_empty())
            })
        },
        submit,
    );

    view()
        .style_when(is_mobile, |s| s.px_3().pb_2().pt_1().gap_1())
        .style_when(!is_mobile, |s| s.px_6().pb_3().pt_1p5().gap_1p5())
        .items_center()
        .child(when(
            move || store.read(|app| app.has_failed_dispatch()),
            move || {
                quiet_button(
                    "recover-dispatch",
                    "找回未派出的任务",
                    || false,
                    || false,
                    move || store.mutate(|app| app.recover_dispatch_draft()),
                )
            },
        ))
        .child(assist_popovers(store))
        .child(glass_capsule(
            "dossier-composer",
            mention_chips(store),
            field,
            left,
            right,
        ))
}

// ---------------------------------------------------------------- Dossier

fn project_dossier_view(store: AppStore) -> impl IntoElement {
    view()
        .test_id("project-dossier")
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .child(dossier_header(store))
        .child(action_confirm_banner(store))
        .child(scroll().flex_1().child({
            let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
            view()
                .w_full()
                .items_center()
                .style_when(is_mobile, |s| s.px_4().pt_5().pb_6())
                .style_when(!is_mobile, |s| s.px_6().pt_8().pb_6())
                .child(
                    view()
                        .w_full()
                        .max_w(px(FOLIO_MAX_W))
                        .style_when(is_mobile, |s| s.gap_6())
                        .style_when(!is_mobile, |s| s.gap_8())
                        .child(definition_section(store))
                        .child(project_views_section(store))
                        .child(automations_section(store))
                        .child(verdict_section(store))
                        .child(timeline_section(store)),
                )
        }))
        .child(dossier_composer(store))
}

// ---------------------------------------------------------------- Thread workbench

/// The thread's one 48pt header (v8 `renderThreadWorkbench`): `<项目> / <线程>` with a quiet
/// branch chip, then `停止` while a turn runs and the `活页` toggle. Agent, progress, Diff and send
/// sit in the composer bar; the thread list is the sidebar.
fn thread_workbench_view(store: AppStore) -> impl IntoElement {
    let branch = computed(move || store.read(DesktopAppState::active_thread_workdir_pill));
    let local_workdir = computed(move || store.read(DesktopAppState::active_thread_local_workdir));
    let is_running = computed(move || {
        store.read(|app| {
            app.active_thread().is_some_and(|t| {
                t.status != ThreadStatus::Archived
                    && (t.current_run.is_some() || t.status == ThreadStatus::Running)
            })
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
    let left = view()
        .flex_row()
        .items_center()
        .gap_2()
        .style_when(is_mobile, |s| s.flex_wrap())
        .style_when(!is_mobile, |s| s.flex_1())
        .min_w(px(0.0))
        .child(when(
            move || !is_mobile,
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .min_w(px(0.0))
                    .child(quiet_button(
                        "thread-crumb-project",
                        move || {
                            store.read(|app| {
                                SharedString::from(
                                    app.active_project()
                                        .map(|p| p.name.clone())
                                        .unwrap_or_else(|| "项目".to_owned()),
                                )
                            })
                        },
                        || false,
                        || false,
                        move || store.set_project_mode(ProjectMode::Dossier),
                    ))
                    .child(crumb_sep())
                    .child(
                        text(move || {
                            store.read(|app| {
                                SharedString::from(
                                    app.active_thread()
                                        .map(|t| t.title.clone().unwrap_or_else(|| t.id.0.clone()))
                                        .unwrap_or_default(),
                                )
                            })
                        })
                        .test_id("thread-crumb-title")
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .number_of_lines(1)
                        .text_color(ui::fg),
                    )
            },
        ))
        .child(when(
            move || is_archived.get(),
            || pill_badge("已归档", false),
        ))
        .child(when(
            move || branch.with(Option::is_some),
            move || {
                view()
                    .test_id("thread-branch-chip")
                    .flex_shrink_0()
                    .px_1p5()
                    .py_0p5()
                    .rounded(px(5.0))
                    .bg(ui::muted_bg)
                    .child(
                        text(move || SharedString::from(branch.get().unwrap_or_default()))
                            .text_xs()
                            .font_family("ui-monospace")
                            .number_of_lines(1)
                            .text_color(ui::muted_fg),
                    )
            },
        ));
    let right = view()
        .flex_row()
        .style_when(is_mobile, |s| s.flex_wrap())
        .items_center()
        .gap_1()
        .flex_shrink_0()
        .child(when(
            move || is_running.get(),
            move || {
                icon_label_button(
                    "thread-header-stop-btn",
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
            move || local_workdir.with(Option::is_some),
            move || {
                menu_select(
                    "thread-workdir-menu",
                    "工作目录",
                    "目录",
                    68.0,
                    || {
                        vec![
                            MenuOption::new("finder", "在 Finder 打开"),
                            MenuOption::new("terminal", "在终端打开"),
                            MenuOption::new("copy", "复制路径"),
                        ]
                    },
                    || None,
                    || false,
                    move |v: &str| {
                        let Some(path) = local_workdir.get_untracked() else {
                            return;
                        };
                        match v {
                            "finder" => store.open_workdir_in_finder(path),
                            "terminal" => store.open_workdir_in_terminal(path),
                            "copy" => store.copy_text(path, "路径"),
                            _ => {}
                        }
                    },
                )
            },
        ))
        .child(when(
            move || can_toggle_archive.get() && !is_archived.get(),
            move || {
                quiet_button(
                    "thread-archive-btn",
                    "归档",
                    || false,
                    move || store.read(|app| app.is_unpaired()),
                    move || {
                        let lane = store.read_untracked(|app| app.active_lane.clone());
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
                        let lane = store.read_untracked(|app| app.active_lane.clone());
                        store.set_thread_archived(lane, false);
                    },
                )
            },
        ))
        .child(cli_escape_menu(store))
        .child(inspector_toggle_button(store, "thread-inspector-toggle"));
    view()
        .test_id("thread-workbench")
        .flex_1()
        .min_w(px(0.0))
        .child(header_bar(left, right))
        .child(action_confirm_banner(store))
        .child(thread_workspace_view(store))
}

/// Renders the project route: the narrative dossier, or one of the project's threads.
pub(crate) fn project_workbench_view(store: AppStore) -> impl IntoElement {
    let mode = computed(move || {
        store.read(|app| match app.route {
            DesktopRoute::Project { mode, .. } => mode,
            _ => ProjectMode::Dossier,
        })
    });
    view()
        .flex_1()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        // Editor signals and callbacks must never follow a different project.
        .child(each(
            computed(move || {
                store.read(|app| match &app.route {
                    DesktopRoute::Project {
                        project_id,
                        mode: ProjectMode::Dossier,
                    } => vec![project_id.clone()],
                    _ => Vec::new(),
                })
            }),
            |id: &ProjectId| id.0.clone(),
            move |_, _| project_dossier_view(store),
        ))
        .child(when(
            move || mode.get() == ProjectMode::Thread,
            move || thread_workbench_view(store),
        ))
}
