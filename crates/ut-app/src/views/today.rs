//! Global `今日` pure decision queue and cross-project overview board (12 §5.1, D26).
//!
//! Intentionally has NO bottom chat composer: focuses strictly on unilateral decision items
//! (opening into the right-hand `活页` inspector without leaving `今日`) and a calm cross-project
//! status board.

use nsh_core::prelude::*;
use ut_client::app_state::{
    ApprovalQueueGroup, DesktopAppState, InspectorState, ProjectTab, TodayBoardTab,
    UNGROUPED_PROJECT_LABEL, format_channel, format_patrol_status, format_waiting_kind,
};
use ut_protocol::api::types::{ApprovalId, OutboxId};
use ut_protocol::api::views::{
    EntityKind, OutboxStatus, PatrolStatus, ProjectView, ThreadStatus, WaitingKind, WaitingView,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{clickable_row, empty_state, pill_badge, quiet_button, status_dot, tab_button},
};

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn waiting_dot_color(kind: WaitingKind) -> AdaptiveColor {
    match kind {
        WaitingKind::SeatAlert | WaitingKind::NeedsYou => ui::status_danger_color(),
        _ => ui::status_pending_color(),
    }
}

fn resolve_waiting_outbox(app: &DesktopAppState, w: &WaitingView) -> Option<OutboxId> {
    match w.target.entity {
        EntityKind::Outbox => Some(OutboxId(w.target.id.clone())),
        EntityKind::Approval => app
            .session
            .store
            .approvals
            .get(&ApprovalId(w.target.id.clone()))
            .and_then(|a| a.outbox_id.clone())
            .filter(|ob_id| app.session.store.outbox.contains_key(ob_id)),
        _ => None,
    }
}

fn open_waiting_in_inspector(store: AppStore, w: &WaitingView) {
    let resolved_outbox = store.read_untracked(|app| resolve_waiting_outbox(app, w));
    if let Some(ob_id) = resolved_outbox {
        store.open_outbox_inspector(ob_id);
        return;
    }
    match w.target.entity {
        EntityKind::Approval => store.open_approval_inspector(ApprovalId(w.target.id.clone())),
        EntityKind::Outbox => store.open_outbox_inspector(OutboxId(w.target.id.clone())),
        EntityKind::Seat => store.open_seat(),
        EntityKind::Project => {
            if let Some(pid) = &w.project_id {
                store.open_project(pid.clone(), ProjectTab::Status);
            }
        }
        _ => {
            if let Some(pid) = &w.project_id {
                store.open_project(pid.clone(), ProjectTab::Status);
            } else {
                store.select_waiting_item(w.id.clone());
            }
        }
    }
}

fn project_board_dot(app: &DesktopAppState, p: &ProjectView) -> AdaptiveColor {
    if p.patrol.status == PatrolStatus::Failed || p.config.error.is_some() {
        return ui::status_danger_color();
    }
    if p.outbox_pending > 0 || !app.session.store.waiting_for_project(&p.id).is_empty() {
        return ui::status_pending_color();
    }
    let has_running = app
        .session
        .store
        .threads_for_project(&p.id)
        .into_iter()
        .any(|t| t.current_run.is_some() || t.status == ThreadStatus::Running);
    if has_running || p.patrol.status == PatrolStatus::Running {
        return ui::status_online_color();
    }
    ui::muted_fg()
}

fn project_board_row(store: AppStore, proj: ReadSignal<ProjectView>) -> impl IntoElement {
    let pid = proj.get_untracked().id;
    let pid_dot = pid.clone();
    let pid_counts = pid.clone();
    let pid_press = pid.clone();
    let row_id = format!("today-project-{}", pid.0);

    clickable_row(
        &row_id,
        || false,
        move || store.open_project(pid_press.clone(), ProjectTab::Status),
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .px_3()
            .py_3()
            .gap_4()
            .border_b_1()
            .border_color(ui::border_color)
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2p5()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(status_dot(move || {
                        store.read(|app| {
                            app.session
                                .store
                                .projects
                                .get(&pid_dot)
                                .map(|p| project_board_dot(app, p))
                                .unwrap_or_else(ui::muted_fg)
                        })
                    }))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap_0p5()
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        text(move || {
                                            proj.with(|p| SharedString::from(p.name.clone()))
                                        })
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .number_of_lines(1)
                                        .text_color(ui::fg),
                                    )
                                    .child(
                                        text(move || {
                                            proj.with(|p| {
                                                let g = p
                                                    .group
                                                    .as_deref()
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                    .unwrap_or(UNGROUPED_PROJECT_LABEL);
                                                SharedString::from(g.to_owned())
                                            })
                                        })
                                        .text_xs()
                                        .text_color(ui::muted_fg),
                                    ),
                            )
                            .child(
                                text(move || {
                                    proj.with(|p| {
                                        let patrol = format_patrol_status(p.patrol.status);
                                        match p.patrol.summary.as_deref() {
                                            Some(sum) if !sum.is_empty() => {
                                                SharedString::from(format!("巡检{patrol} · {sum}"))
                                            }
                                            _ => SharedString::from(format!("巡检{patrol}")),
                                        }
                                    })
                                })
                                .text_xs()
                                .number_of_lines(1)
                                .text_color(ui::muted_fg),
                            ),
                    ),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child(
                        text(move || {
                            store.read(|app| {
                                let pending_outbox = app
                                    .session
                                    .store
                                    .outbox_for_project(&pid_counts)
                                    .into_iter()
                                    .filter(|o| {
                                        matches!(
                                            o.status,
                                            OutboxStatus::QueuedUnsent
                                                | OutboxStatus::AwaitingAuth
                                                | OutboxStatus::Failed
                                                | OutboxStatus::Unknown
                                        )
                                    })
                                    .count();
                                let waiting =
                                    app.session.store.waiting_for_project(&pid_counts).len();
                                let pending = pending_outbox.max(waiting);
                                let running = app
                                    .session
                                    .store
                                    .threads_for_project(&pid_counts)
                                    .into_iter()
                                    .filter(|t| {
                                        t.current_run.is_some() || t.status == ThreadStatus::Running
                                    })
                                    .count();
                                SharedString::from(format!("待批 {pending} · 运行 {running}"))
                            })
                        })
                        .text_xs()
                        .text_color(ui::muted_fg),
                    )
                    .child(text("→").text_xs().text_color(ui::muted_fg)),
            ),
    )
}

/// Renders the `今日` pure decision & cross-project overview route.
pub(crate) fn today_view(store: AppStore) -> impl IntoElement {
    let waiting_items = computed(move || {
        store.read(|app| {
            app.session
                .store
                .waiting_sorted()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let queue_groups = computed(move || store.read(|app| app.approval_queue_groups()));
    let board_tab = computed(move || store.read(|app| app.today_board_tab));
    let board_projects = computed(move || {
        store.read(|app| {
            app.today_board_projects()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    scroll().flex_1().bg(ui::surface_bg).child(
        view().w_full().items_center().px_6().py_8().child(
            view()
                .w_full()
                .max_w(px(840.0))
                .gap_8()
                // 1. Page header
                .child(
                    view()
                        .gap_1p5()
                        .child(
                            text("今日")
                                .test_id("route-title")
                                .text_2xl()
                                .font_weight(FontWeight::BOLD)
                                .text_color(ui::fg),
                        )
                        .child(
                            text(move || {
                                store.read(|app| {
                                    let waiting = app.waiting_count();
                                    let projects = app.session.store.projects.len();
                                    let active = app.running_and_review_threads();
                                    let running = active
                                        .iter()
                                        .filter(|t| {
                                            t.current_run.is_some()
                                                || t.status == ThreadStatus::Running
                                        })
                                        .count();
                                    let review = active.len().saturating_sub(running);
                                    if review > 0 {
                                        SharedString::from(format!(
                                            "{waiting} 件事等你定夺 · {projects} 个项目 · {running} 条运行中 · {review} 条待复核"
                                        ))
                                    } else {
                                        SharedString::from(format!(
                                            "{waiting} 件事等你定夺 · {projects} 个项目 · {running} 条线程运行中"
                                        ))
                                    }
                                })
                            })
                            .test_id("today-summary")
                            .text_sm()
                            .text_color(ui::muted_fg),
                        ),
                )
                // 2. Unified approval queue with empty groups hidden.
                .child(
                    view()
                        .test_id("approval-queue-groups")
                        .gap_2()
                        .child(each(
                            queue_groups,
                            |g: &ApprovalQueueGroup| g.id,
                            |g_sig, _| {
                                view()
                                    .test_id(g_sig.get_untracked().id)
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .px_3()
                                    .py_2()
                                    .border_b_1()
                                    .border_color(ui::border_color)
                                    .child(text(move || {
                                        g_sig.with(|g| SharedString::from(g.title))
                                    }).text_xs().font_weight(FontWeight::SEMIBOLD).text_color(ui::fg))
                                    .child(text(move || {
                                        g_sig.with(|g| SharedString::from(format!("{}", g.count)))
                                    }).text_xs().text_color(ui::muted_fg))
                            },
                        )),
                )
                // 3. Decision queue (`待你定夺`)
                .child(
                    view()
                        .gap_3()
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            text("待你定夺")
                                                .text_base()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ui::fg),
                                        )
                                        .child(pill_badge(
                                            move || {
                                                SharedString::from(format!(
                                                    "{}",
                                                    waiting_items.with(Vec::len)
                                                ))
                                            },
                                            false,
                                        )),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            text("点开在右侧活页核对，确认后发出")
                                                .text_xs()
                                                .text_color(ui::muted_fg),
                                        )
                                        .child(quiet_button(
                                            "nav-waiting",
                                            "分类队列",
                                            || false,
                                            || false,
                                            move || store.open_waiting(),
                                        )),
                                ),
                        )
                        .child(when(
                            move || waiting_items.with(Vec::is_empty),
                            || {
                                view()
                                    .rounded(ui::radius)
                                    .border_1()
                                    .border_color(ui::border_color)
                                    .bg(ui::card_bg)
                                    .child(empty_state("全部处理完成"))
                            },
                        ))
                        .child(when(
                            move || waiting_items.with(|list| !list.is_empty()),
                            move || {
                                view()
                                    .rounded(ui::radius)
                                    .border_1()
                                    .border_color(ui::border_color)
                                    .bg(ui::surface_bg)
                                    .overflow_hidden()
                                    .child(each(
                                        waiting_items,
                                        |w: &WaitingView| w.id.clone(),
                                        move |w_sig, _| {
                                            let w_init = w_sig.get_untracked();
                                            let clean = sanitize_id(&w_init.id);
                                            let row_tid = format!("today-waiting-{clean}");
                                            let btn_tid = format!("today-action-{clean}");

                                            let is_selected = computed(move || {
                                                let w = w_sig.get();
                                                store.read(|app| {
                                                    let Some(insp) = &app.inspector else {
                                                        return false;
                                                    };
                                                    if let Some(ob_id) =
                                                        resolve_waiting_outbox(app, &w)
                                                    {
                                                        return matches!(
                                                            insp,
                                                            InspectorState::Outbox(id)
                                                                if id == &ob_id
                                                        );
                                                    }
                                                    matches!(
                                                        (w.target.entity, insp),
                                                        (
                                                            EntityKind::Approval,
                                                            InspectorState::Approval(aid)
                                                        ) if aid.0 == w.target.id
                                                    )
                                                })
                                            });

                                            let cta_label = move || {
                                                let w = w_sig.get();
                                                store.read(|app| {
                                                    if resolve_waiting_outbox(app, &w).is_some() {
                                                        SharedString::from("核对并发出 →")
                                                    } else {
                                                        SharedString::from("处理 →")
                                                    }
                                                })
                                            };

                                            view()
                                                .test_id(&row_tid)
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .px_4()
                                                .py_3()
                                                .gap_3()
                                                .border_b_1()
                                                .border_color(ui::border_color)
                                                .bg(move || {
                                                    if is_selected.get() {
                                                        ui::accent_bg()
                                                    } else {
                                                        ui::surface_bg()
                                                    }
                                                })
                                                .child(
                                                    view()
                                                        .flex_row()
                                                        .items_center()
                                                        .gap_2p5()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .child(status_dot(move || {
                                                            w_sig.with(|w| waiting_dot_color(w.kind))
                                                        }))
                                                        .child(
                                                            view()
                                                                .flex_1()
                                                                .min_w(px(0.0))
                                                                .gap_0p5()
                                                                .child(
                                                                    text(move || {
                                                                        w_sig.with(|w| {
                                                                            SharedString::from(
                                                                                w.title.clone(),
                                                                            )
                                                                        })
                                                                    })
                                                                    .text_sm()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .number_of_lines(1)
                                                                    .text_color(ui::fg),
                                                                )
                                                                .child(
                                                                    text(move || {
                                                                        let w = w_sig.get();
                                                                        store.read(|app| {
                                                                            let kind =
                                                                                format_waiting_kind(
                                                                                    w.kind,
                                                                                );
                                                                            let proj = w
                                                                                .project_id
                                                                                .as_ref()
                                                                                .and_then(|pid| {
                                                                                    app.session
                                                                                        .store
                                                                                        .projects
                                                                                        .get(pid)
                                                                                })
                                                                                .map(|p| {
                                                                                    p.name.as_str()
                                                                                });
                                                                            let extra =
                                                                                resolve_waiting_outbox(
                                                                                    app, &w,
                                                                                )
                                                                                .and_then(|ob_id| {
                                                                                    app.session
                                                                                        .store
                                                                                        .outbox
                                                                                        .get(&ob_id)
                                                                                })
                                                                                .map(|ob| {
                                                                                    format!(
                                                                                        "{} → {}",
                                                                                        format_channel(
                                                                                            ob.channel
                                                                                        ),
                                                                                        ob.target
                                                                                            .display
                                                                                    )
                                                                                });
                                                                            let mut parts = vec![
                                                                                kind.to_owned(),
                                                                            ];
                                                                            if let Some(p) = proj {
                                                                                parts.push(
                                                                                    p.to_owned(),
                                                                                );
                                                                            }
                                                                            if let Some(e) = extra {
                                                                                parts.push(e);
                                                                            }
                                                                            SharedString::from(
                                                                                parts.join(" · "),
                                                                            )
                                                                        })
                                                                    })
                                                                    .text_xs()
                                                                    .number_of_lines(1)
                                                                    .text_color(ui::muted_fg),
                                                                ),
                                                        ),
                                                )
                                                .child(quiet_button(
                                                    &btn_tid,
                                                    cta_label,
                                                    move || is_selected.get(),
                                                    || false,
                                                    move || {
                                                        let w = w_sig.get_untracked();
                                                        open_waiting_in_inspector(store, &w);
                                                    },
                                                ))
                                        },
                                    ))
                            },
                        )),
                )
                // 3. Cross-project overview board (`项目总览`)
                .child(
                    view()
                        .gap_3()
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    text("项目总览")
                                        .text_base()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ui::fg),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_1()
                                        .child(tab_button(
                                            "board-tab-attention",
                                            TodayBoardTab::Attention.label(),
                                            move || board_tab.get() == TodayBoardTab::Attention,
                                            move || {
                                                store.set_today_board_tab(TodayBoardTab::Attention)
                                            },
                                        ))
                                        .child(tab_button(
                                            "board-tab-all",
                                            TodayBoardTab::All.label(),
                                            move || board_tab.get() == TodayBoardTab::All,
                                            move || store.set_today_board_tab(TodayBoardTab::All),
                                        ))
                                        .child(tab_button(
                                            "board-tab-grouped",
                                            TodayBoardTab::Grouped.label(),
                                            move || board_tab.get() == TodayBoardTab::Grouped,
                                            move || {
                                                store.set_today_board_tab(TodayBoardTab::Grouped)
                                            },
                                        )),
                                ),
                        )
                        .child(when(
                            move || board_projects.with(Vec::is_empty),
                            || {
                                view()
                                    .rounded(ui::radius)
                                    .border_1()
                                    .border_color(ui::border_color)
                                    .bg(ui::card_bg)
                                    .child(empty_state("当前没有需要特别关注的项目"))
                            },
                        ))
                        .child(when(
                            move || {
                                board_projects.with(|list| !list.is_empty())
                                    && board_tab.get() != TodayBoardTab::Grouped
                            },
                            move || {
                                view()
                                    .rounded(ui::radius)
                                    .border_1()
                                    .border_color(ui::border_color)
                                    .bg(ui::surface_bg)
                                    .overflow_hidden()
                                    .child(each(
                                        board_projects,
                                        |p: &ProjectView| p.id.0.clone(),
                                        move |proj, _| project_board_row(store, proj),
                                    ))
                            },
                        ))
                        .child(when(
                            move || {
                                board_projects.with(|list| !list.is_empty())
                                    && board_tab.get() == TodayBoardTab::Grouped
                            },
                            move || {
                                let grouped_board = computed(move || {
                                    let list = board_projects.get();
                                    let mut groups: Vec<(String, Vec<ProjectView>)> = Vec::new();
                                    for p in list {
                                        let label = p
                                            .group
                                            .as_deref()
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or(UNGROUPED_PROJECT_LABEL)
                                            .to_owned();
                                        if let Some(last) = groups.last_mut()
                                            && last.0 == label
                                        {
                                            last.1.push(p);
                                        } else {
                                            groups.push((label, vec![p]));
                                        }
                                    }
                                    groups
                                });
                                view().gap_3().child(each(
                                    grouped_board,
                                    |(g, _): &(String, Vec<ProjectView>)| g.clone(),
                                    move |grp_sig, _| {
                                        let g_name = grp_sig.get_untracked().0;
                                        let items_sig =
                                            computed(move || grp_sig.with(|(_, ps)| ps.clone()));
                                        view()
                                            .gap_1()
                                            .child(
                                                view()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .px_1()
                                                    .child(
                                                        text(g_name)
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(ui::muted_fg),
                                                    )
                                                    .child(
                                                        text(move || {
                                                            SharedString::from(format!(
                                                                "{}",
                                                                items_sig.with(Vec::len)
                                                            ))
                                                        })
                                                        .text_xs()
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
                                                        items_sig,
                                                        |p: &ProjectView| p.id.0.clone(),
                                                        move |proj, _| {
                                                            project_board_row(store, proj)
                                                        },
                                                    )),
                                            )
                                    },
                                ))
                            },
                        )),
                ),
        ),
    )
}
