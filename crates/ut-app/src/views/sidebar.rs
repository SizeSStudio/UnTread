//! High-concurrency Direction A v8 single-tree left sidebar (12 §5.1, D26).
//!
//! Layout:
//! - E3 mark + `UnTread`, sun / moon appearance toggle
//! - `搜索 ⌘K` command palette trigger and the quiet `随手记` (`⌘⇧N`) quick capture
//! - Top-level nav (`今日` with pending count badge, `主对话`, `知识库`)
//! - `项目 N` header + `● 运行中 M` quick-jump popover + `+` native folder picker
//! - IME-safe keyword filter + `仅看活跃` toggle
//! - Collapsible project groups with independently expandable 4-thread-capped project trees
//! - Persistent bottom seat & connection capsule (opens Settings → 席位与健康), `配对` (opens
//!   Settings → 配对与设备 or unpaired onboarding) and `设置` (`⌘,`)

use nsh_core::prelude::*;
use ut_client::app_state::{
    DesktopAppState, DesktopRoute, PINNED_PROJECT_LABEL, ProjectMode, SettingsSection,
    format_seat_badge,
};
use ut_client::local_updater::{LocalUpdateCommit, LocalUpdatePhase, short_sha};
use ut_protocol::api::types::AgentSlot;
use ut_protocol::api::views::{ProjectView, SeatPhase, ThreadStatus, ThreadView};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        ButtonTone, action_button, clickable_row, icon_button, icon_label_button, ime_input_field,
        more_actions, pill_badge, quiet_button, quiet_button_with_tooltip, status_dot,
    },
    icons::{Icon, icon, logo},
};

const THREAD_FOLD_LIMIT: usize = 4;

// Fold only ordinary threads. Keep the list flat even for nested delegates, and don't lose
// children when filtering, paging, or archiving hides their parent.
fn project_rows(
    app: &DesktopAppState,
    source: Vec<&ThreadView>,
    expanded: bool,
) -> Vec<ThreadView> {
    let (mut roots, children): (Vec<_>, Vec<_>) =
        source.into_iter().partition(|t| t.relation.is_none());
    if !expanded && roots.len() > THREAD_FOLD_LIMIT {
        roots.sort_by_key(|t| {
            let selected = t.id == app.active_lane
                || children
                    .iter()
                    .any(|c| c.id == app.active_lane && c.parent_lane.as_ref() == Some(&t.id));
            let important = app.is_thread_unread(&t.id)
                || t.pinned
                || t.current_run.is_some()
                || t.status == ThreadStatus::Running
                || t.children_summary.is_some_and(|s| s.active() > 0);
            (!selected, !important)
        });
        roots.truncate(THREAD_FOLD_LIMIT);
    }

    // Determine orphans against the store, not the four rows that survived folding.
    let query = app.sidebar_filter.trim().to_lowercase();
    let exceptions = children.into_iter().filter(|child| {
        child.id == app.active_lane
            || (!query.is_empty()
                && child
                    .title
                    .as_ref()
                    .is_some_and(|title| title.to_lowercase().contains(&query)))
            || child
                .parent_lane
                .as_ref()
                .and_then(|id| app.session.store.threads.get(id))
                .is_none_or(|parent| {
                    parent.status == ThreadStatus::Archived || parent.project_id != child.project_id
                })
    });
    roots.into_iter().chain(exceptions).cloned().collect()
}

fn project_status_dot_color(
    app: &ut_client::app_state::DesktopAppState,
    project: &ProjectView,
) -> Option<AdaptiveColor> {
    match app.project_signal(project) {
        ut_client::app_state::ProjectSignal::Attention => Some(ui::status_pending_color()),
        ut_client::app_state::ProjectSignal::Running => Some(ui::status_online_color()),
        ut_client::app_state::ProjectSignal::Danger | ut_client::app_state::ProjectSignal::Idle => {
            None
        }
    }
}

fn update_dot_color(phase: LocalUpdatePhase) -> AdaptiveColor {
    match phase {
        LocalUpdatePhase::Ready | LocalUpdatePhase::UpToDate => ui::status_online_color(),
        LocalUpdatePhase::Failed => ui::status_danger_color(),
        LocalUpdatePhase::Available
        | LocalUpdatePhase::Checking
        | LocalUpdatePhase::Building
        | LocalUpdatePhase::WaitingIdle
        | LocalUpdatePhase::Applying => ui::status_pending_color(),
    }
}

/// T3 Code-style quiet sidebar bottom update banner + click-to-preview popover (`main` tracking).
fn sidebar_update_banner(store: AppStore) -> impl IntoElement {
    let open = signal(false);
    let commits = computed(move || {
        store.read(|app| {
            app.local_update
                .as_ref()
                .map(|u| u.commits.iter().take(5).cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let phase_memo = computed(move || {
        store.read(|app| {
            let running = app.running_desktop_commit();
            app.local_update
                .as_ref()
                .map(|u| u.effective_phase(running))
                .unwrap_or(LocalUpdatePhase::UpToDate)
        })
    });

    ui::controls::anchored_panel(
        move || open.get(),
        move |next| open.set(next),
        view()
            .test_id("sidebar-update-banner")
            .role(AccessibilityRole::Button)
            .focusable(true)
            .label("本地 main 更新状态")
            .accessibility_state(move || AccessibilityState {
                expanded: Some(open.get()),
                ..Default::default()
            })
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .py_1p5()
            .rounded(px(ui::tokens::CORNER_ITEM))
            .border_1()
            .border_color(ui::border_color)
            .bg(ui::card_bg)
            .hover(|s| s.bg(ui::accent_bg))
            .active(|s| s.opacity(0.85))
            .focus_visible(|s| {
                s.outline(px(2.0))
                    .outline_color(move || nsh_base::theme().ring)
            })
            .child(status_dot(move || update_dot_color(phase_memo.get())))
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        text(move || {
                            store.read(|app| {
                                let running = app.running_desktop_commit();
                                SharedString::from(
                                    app.local_update
                                        .as_ref()
                                        .map(|u| u.sidebar_headline(running))
                                        .unwrap_or_default(),
                                )
                            })
                        })
                        .test_id("sidebar-update-title")
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .number_of_lines(1)
                        .text_color(ui::fg),
                    )
                    .child(
                        text(move || {
                            store.read(|app| {
                                let running = app.running_desktop_commit();
                                SharedString::from(
                                    app.local_update
                                        .as_ref()
                                        .map(|u| u.sidebar_subline(running))
                                        .unwrap_or_default(),
                                )
                            })
                        })
                        .test_id("sidebar-update-subline")
                        .text_xs()
                        .number_of_lines(1)
                        .text_color(ui::muted_fg),
                    ),
            )
            .child(when(
                move || {
                    store.read(|app| {
                        let running = app.running_desktop_commit();
                        app.local_update
                            .as_ref()
                            .and_then(|u| u.primary_action_label(running))
                            .is_some()
                    })
                },
                move || {
                    view()
                        .px_1p5()
                        .py_0p5()
                        .rounded(px(6.0))
                        .bg(ui::accent_bg)
                        .child(
                            text(move || {
                                store.read(|app| {
                                    let running = app.running_desktop_commit();
                                    SharedString::from(
                                        app.local_update
                                            .as_ref()
                                            .and_then(|u| u.primary_action_label(running))
                                            .unwrap_or(""),
                                    )
                                })
                            })
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::fg),
                        )
                },
            )),
        view()
            .test_id("sidebar-update-popover")
            .w(px(296.0))
            .p_3()
            .gap_2p5()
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
                            .child(status_dot(move || update_dot_color(phase_memo.get())))
                            .child(
                                text(move || {
                                    store.read(|app| {
                                        let running = app.running_desktop_commit();
                                        SharedString::from(
                                            app.local_update
                                                .as_ref()
                                                .map(|u| u.sidebar_headline(running))
                                                .unwrap_or_else(|| "本地 main 更新".to_owned()),
                                        )
                                    })
                                })
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                            ),
                    )
                    .child(
                        text(move || {
                            store.read(|app| {
                                let cur = short_sha(app.running_desktop_commit());
                                let rem = app
                                    .local_update
                                    .as_ref()
                                    .and_then(|u| u.target_sha())
                                    .map(short_sha)
                                    .unwrap_or("main");
                                SharedString::from(format!("{cur} → {rem}"))
                            })
                        })
                        .text_xs()
                        .tabular_nums()
                        .text_color(ui::muted_fg),
                    ),
            )
            // Component breakdown & live-session reassurance
            .child(
                text(move || {
                    store.read(|app| {
                        let running = app.running_desktop_commit();
                        let Some(u) = &app.local_update else {
                            return SharedString::from("");
                        };
                        let pending = u.pending_component_labels(running);
                        let mut parts = Vec::new();
                        if !pending.is_empty() {
                            parts.push(format!("将更新：{}", pending.join("、")));
                        }
                        if u.node_stays_untouched() {
                            parts.push("节点未改动，不会中断活会话".to_owned());
                        }
                        if u.pending_components.iter().any(|c| c != "ut-app") {
                            if u.active_runs_known && u.active_runs > 0 {
                                parts.push(format!(
                                    "当前有 {} 个进行中任务，后端将等空闲自动热更",
                                    u.active_runs
                                ));
                            } else if !u.active_runs_known {
                                parts.push("无法确认任务是否空闲，后端暂不替换".to_owned());
                            }
                        }
                        if let Some(err) = u.error.as_deref().filter(|s| !s.is_empty()) {
                            parts.push(format!("错误：{err}"));
                        }
                        SharedString::from(parts.join(" · "))
                    })
                })
                .text_xs()
                .text_color(ui::muted_fg),
            )
            // Commit preview list
            .child(when(
                move || commits.with(|c| !c.is_empty()),
                move || {
                    view()
                        .gap_1()
                        .p_2()
                        .rounded(px(ui::tokens::CORNER_ITEM))
                        .bg(ui::surface_bg)
                        .border_1()
                        .border_color(ui::border_color)
                        .child(each(
                            commits,
                            |c: &LocalUpdateCommit| c.sha.clone(),
                            |c, _| {
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        text(move || {
                                            c.with(|item| {
                                                SharedString::from(item.short_sha.clone())
                                            })
                                        })
                                        .text_xs()
                                        .tabular_nums()
                                        .text_color(ui::muted_fg),
                                    )
                                    .child(
                                        text(move || {
                                            c.with(|item| SharedString::from(item.subject.clone()))
                                        })
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_xs()
                                        .number_of_lines(1)
                                        .text_color(ui::fg),
                                    )
                            },
                        ))
                },
            ))
            // Primary & secondary actions (T3 Code "Update / Restart" + "Later")
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .child(action_button(
                                "sidebar-update-primary-btn",
                                move || {
                                    SharedString::from(match phase_memo.get() {
                                        LocalUpdatePhase::Available => "拉取并更新",
                                        LocalUpdatePhase::Ready => "立即重启更新",
                                        LocalUpdatePhase::WaitingIdle => "检查是否空闲",
                                        LocalUpdatePhase::Failed => "重试更新",
                                        LocalUpdatePhase::Building => "后台构建中…",
                                        LocalUpdatePhase::Checking => "检查中…",
                                        LocalUpdatePhase::Applying => "正在重启…",
                                        LocalUpdatePhase::UpToDate => "检查更新",
                                    })
                                },
                                true,
                                move || phase_memo.get().is_busy(),
                                move || {
                                    open.set(false);
                                    match phase_memo.get_untracked() {
                                        LocalUpdatePhase::Available | LocalUpdatePhase::Failed => {
                                            store.sync_local_updates();
                                        }
                                        LocalUpdatePhase::Ready => {
                                            store.apply_local_update(false, false);
                                        }
                                        LocalUpdatePhase::WaitingIdle => {
                                            store.check_local_updates();
                                        }
                                        _ => store.check_local_updates(),
                                    }
                                },
                            ))
                            .child(when(
                                move || {
                                    store.read(|app| {
                                        let running = app.running_desktop_commit();
                                        app.local_update.as_ref().is_some_and(|u| {
                                            u.effective_phase(running) == LocalUpdatePhase::Ready
                                                && u.active_runs_known
                                                && u.active_runs > 0
                                                && u.pending_components
                                                    .iter()
                                                    .any(|c| c == "ut-app")
                                                && u.pending_components
                                                    .iter()
                                                    .any(|c| c != "ut-app")
                                        })
                                    })
                                },
                                move || {
                                    quiet_button(
                                        "sidebar-update-app-only-btn",
                                        "仅重启桌面",
                                        || false,
                                        || false,
                                        move || {
                                            open.set(false);
                                            store.apply_local_update(false, true);
                                        },
                                    )
                                },
                            )),
                    )
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(when(
                                move || !phase_memo.get().is_busy(),
                                move || {
                                    quiet_button(
                                        "sidebar-update-later-btn",
                                        "稍后",
                                        || false,
                                        || false,
                                        move || {
                                            open.set(false);
                                            store.dismiss_local_update_banner();
                                        },
                                    )
                                },
                            ))
                            .child(quiet_button(
                                "sidebar-update-settings-btn",
                                "设置",
                                || false,
                                || false,
                                move || {
                                    open.set(false);
                                    store.open_settings(SettingsSection::Diagnostics);
                                },
                            )),
                    ),
            ),
    )
}

fn seat_dot_color(app: &ut_client::app_state::DesktopAppState) -> AdaptiveColor {
    if app.is_unpaired() || app.is_connection_refused() {
        return ui::status_danger_color();
    }
    if let Some(seat) = &app.session.store.seat {
        if seat.phase == SeatPhase::Blocked {
            return ui::status_danger_color();
        }
        if seat.slot == AgentSlot::Fallback || !seat.on_preferred {
            return ui::status_pending_color();
        }
    }
    if !app.session.connection.state().is_connected() {
        return ui::status_pending_color();
    }
    ui::status_online_color()
}

fn unread_count_badge<T: IntoReactive<SharedString>>(
    test_id: &str,
    label: T,
) -> impl IntoElement + use<T> {
    view()
        .test_id(test_id)
        .px_1p5()
        .py_0p5()
        .rounded_full()
        .bg(ui::status_unread_soft)
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::status_unread_color),
        )
}

fn active_thread_counts(app: &ut_client::app_state::DesktopAppState) -> (usize, usize, usize) {
    let list = app.sidebar_attention_threads();
    let mut unread = 0;
    let mut running = 0;
    let mut review = 0;
    for t in list {
        if app.is_thread_unread(&t.id) {
            unread += 1;
        } else if t.current_run.is_some() || t.status == ThreadStatus::Running {
            running += 1;
        } else {
            review += 1;
        }
    }
    (unread, running, review)
}

fn secondary_navigation(store: AppStore) -> impl IntoElement {
    let open = signal(false);
    let current = computed(move || {
        store.read(|app| match app.route {
            DesktopRoute::Board => Some("看板"),
            DesktopRoute::FiveRings => Some("五环"),
            DesktopRoute::Chart => Some("命盘"),
            _ => None,
        })
    });
    let item = move |id: &str, label: &'static str, glyph: Icon, navigate: fn(AppStore)| {
        clickable_row(
            id,
            move || current.get() == Some(label),
            move || {
                open.set(false);
                navigate(store);
            },
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .child(icon(glyph, 15.0, ui::muted_fg))
                .child(text(label).text_sm().text_color(ui::fg)),
        )
    };
    ui::controls::anchored_panel(
        move || open.get(),
        move |next| open.set(next),
        view()
            .test_id("nav-more")
            .role(AccessibilityRole::Button)
            .focusable(true)
            .label("更多页面")
            .accessibility_state(move || AccessibilityState {
                expanded: Some(open.get()),
                selected: current.get().is_some(),
                ..Default::default()
            })
            .flex_row()
            .items_center()
            .gap_2()
            .px_2p5()
            .py_1p5()
            .rounded(px(ui::tokens::CORNER_ITEM))
            .hover(|s| s.bg(ui::accent_bg))
            .style_when(
                move || open.get() || current.get().is_some(),
                |s| s.bg(ui::accent_bg),
            )
            .active(|s| s.opacity(0.85))
            .focus_visible(|s| {
                s.outline(px(2.0))
                    .outline_color(move || nsh_base::theme().ring)
            })
            .child(icon(Icon::More, 15.0, ui::muted_fg))
            .child(text("更多").flex_1().text_sm().text_color(ui::fg))
            .child(
                text(move || SharedString::from(current.get().unwrap_or_default()))
                    .text_sm()
                    .text_color(ui::muted_fg),
            ),
        view()
            .w(px(176.0))
            .p_1()
            .child(item("nav-board", "看板", Icon::Board, AppStore::open_board))
            .child(item(
                "nav-five-rings",
                "五环",
                Icon::Rings,
                AppStore::open_five_rings,
            ))
            .child(item("nav-chart", "命盘", Icon::Chart, AppStore::open_chart)),
    )
}

fn running_popover(store: AppStore) -> impl IntoElement {
    let threads = computed(move || {
        store.read(|app| {
            app.sidebar_attention_threads()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    scroll()
        .test_id("running-popover")
        .w(px(268.0))
        .max_h(px(280.0))
        .child(
            view()
                .p_2()
                .gap_1()
                .child(when(
                    move || threads.with(Vec::is_empty),
                    || {
                        text("暂无动态")
                            .px_1()
                            .py_1()
                            .text_xs()
                            .text_color(ui::muted_fg)
                    },
                ))
                .child(each(
                    threads,
                    |t: &ThreadView| t.id.0.clone(),
                    move |th, _| {
                        let lane = th.get_untracked().id;
                        let lane_dot = lane.clone();
                        let lane_tag = lane.clone();
                        let lane_press = lane.clone();
                        let lane_proj = th.get_untracked().project_id;
                        let jump_id = format!("running-jump-{}", lane.0);
                        clickable_row(
                            &jump_id,
                            || false,
                            move || store.select_thread(lane_press.clone()),
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .px_2()
                                .py_1p5()
                                .gap_2()
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .child(status_dot(move || {
                                            if store.read(|app| app.is_thread_unread(&lane_dot)) {
                                                ui::status_unread_color()
                                            } else {
                                                th.with(|t| {
                                                    if t.current_run.is_some()
                                                        || t.status == ThreadStatus::Running
                                                    {
                                                        ui::status_online_color()
                                                    } else {
                                                        ui::status_pending_color()
                                                    }
                                                })
                                            }
                                        }))
                                        .child(
                                            view()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .child(
                                                    text(move || {
                                                        th.with(|t| {
                                                            SharedString::from(
                                                                t.title.clone().unwrap_or_else(
                                                                    || t.id.0.clone(),
                                                                ),
                                                            )
                                                        })
                                                    })
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .number_of_lines(1)
                                                    .text_color(ui::fg),
                                                )
                                                .child(
                                                    text(move || {
                                                        store.read(|app| {
                                                            let pname = lane_proj
                                                                .as_ref()
                                                                .and_then(|pid| {
                                                                    app.session
                                                                        .store
                                                                        .projects
                                                                        .get(pid)
                                                                })
                                                                .map(|p| p.name.as_str())
                                                                .unwrap_or("主对话");
                                                            let state_tag = if app
                                                                .is_thread_unread(&lane_tag)
                                                            {
                                                                "新回复"
                                                            } else {
                                                                th.with(|t| {
                                                                    if t.current_run.is_some()
                                                                        || t.status
                                                                            == ThreadStatus::Running
                                                                    {
                                                                        "运行中"
                                                                    } else {
                                                                        "待复核"
                                                                    }
                                                                })
                                                            };
                                                            SharedString::from(format!(
                                                                "{pname} · {state_tag}"
                                                            ))
                                                        })
                                                    })
                                                    .text_xs()
                                                    .number_of_lines(1)
                                                    .text_color(ui::muted_fg),
                                                ),
                                        ),
                                )
                                .child(text("→").text_xs().text_color(ui::muted_fg)),
                        )
                    },
                )),
        )
}

fn project_tree_item(store: AppStore, proj: ReadSignal<ProjectView>) -> impl IntoElement {
    let pid = proj.get_untracked().id;
    let pid_has_threads = pid.clone();
    let pid_expanded = pid.clone();
    let pid_toggle = pid.clone();
    let pid_sel = pid.clone();
    let pid_open = pid.clone();
    let pid_dot = pid.clone();
    let pid_threads = pid.clone();
    let pid_more_check = pid.clone();
    let pid_more_label = pid.clone();
    let pid_more_press = pid.clone();

    let expand_btn_id = format!("project-expand-{}", pid.0);
    let proj_btn_id = format!("project-{}", pid.0);
    let more_btn_id = format!("show-all-threads-{}", pid.0);
    let menu_btn_id = format!("project-more-{}", pid.0);
    let pid_menu_pin = pid.clone();
    let pid_menu_new = pid.clone();
    let is_pinned = computed(move || proj.with(|p| p.pinned));

    let pid_unread = pid.clone();
    let unread_badge_id = format!("project-unread-{}", pid.0);
    let project_unread = computed(move || store.read(|app| app.project_unread_count(&pid_unread)));

    let total_thread_count = computed(move || {
        store.read(|app| {
            app.session
                .store
                .threads_for_project(&pid_has_threads)
                .len()
        })
    });

    let is_expanded = computed(move || {
        store.read(|app| {
            let q = app.sidebar_filter.trim().to_lowercase();
            let thread_hit = !q.is_empty()
                && app
                    .session
                    .store
                    .threads_for_project(&pid_expanded)
                    .into_iter()
                    .any(|t| {
                        t.title
                            .as_deref()
                            .is_some_and(|title| title.to_lowercase().contains(&q))
                    });
            thread_hit || app.expanded_projects.contains(&pid_expanded)
        })
    });

    let visible_threads = computed(move || {
        store.read(|app| {
            let all = app.session.store.threads_for_project(&pid_threads);
            let q = app.sidebar_filter.trim().to_lowercase();
            let matched: Vec<&ThreadView> = if !q.is_empty() {
                all.iter()
                    .copied()
                    .filter(|t| {
                        t.title
                            .as_deref()
                            .is_some_and(|title| title.to_lowercase().contains(&q))
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let source: Vec<&ThreadView> = if !matched.is_empty() { matched } else { all };
            let show_all = app.show_all_threads.contains(&pid_threads) || !q.is_empty();
            project_rows(app, source, show_all)
        })
    });

    view()
        .gap_0p5()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_0p5()
                // The chevron alone folds the threads; the row opens the dossier.
                .child(when(
                    move || total_thread_count.get() > 0,
                    move || {
                        let pt = pid_toggle.clone();
                        view()
                            .test_id(&expand_btn_id)
                            .role(AccessibilityRole::Button)
                            .label("展开或折叠线程")
                            .size(px(18.0))
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.0))
                            .hover(|s| s.bg(ui::accent_bg))
                            .on_press(move || store.toggle_project_expanded(pt.clone()))
                            .child(when(
                                move || is_expanded.get(),
                                || icon(Icon::ChevronDown, 11.0, ui::muted_fg),
                            ))
                            .child(when(
                                move || !is_expanded.get(),
                                || icon(Icon::ChevronRight, 11.0, ui::muted_fg),
                            ))
                    },
                ))
                .child(when(
                    move || total_thread_count.get() == 0,
                    || view().w(px(18.0)).flex_shrink_0(),
                ))
                .child(
                    view().flex_1().min_w(px(0.0)).child(clickable_row(
                        &proj_btn_id,
                        move || {
                            store.read(|app| {
                                matches!(
                                    &app.route,
                                    DesktopRoute::Project { project_id, mode }
                                        if project_id == &pid_sel && *mode == ProjectMode::Dossier
                                )
                            })
                        },
                        move || store.open_project_from_sidebar(pid_open.clone()),
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px_2()
                            .py_1p5()
                            .gap_2()
                            .child(
                                text(move || proj.with(|p| SharedString::from(p.name.clone())))
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .style_when(
                                        move || project_unread.get() > 0,
                                        |s| s.font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .number_of_lines(1)
                                    .text_color(ui::fg),
                            )
                            .child(when(
                                move || project_unread.get() > 0,
                                move || {
                                    let bid = unread_badge_id.clone();
                                    unread_count_badge(&bid, move || {
                                        SharedString::from(format!("{}", project_unread.get()))
                                    })
                                },
                            ))
                            .child(when(
                                move || {
                                    project_unread.get() == 0
                                        && store.read(|app| {
                                            app.session
                                                .store
                                                .projects
                                                .get(&pid_dot)
                                                .and_then(|p| project_status_dot_color(app, p))
                                                .is_some()
                                        })
                                },
                                move || {
                                    let pd = pid.clone();
                                    status_dot(move || {
                                        store.read(|app| {
                                            app.session
                                                .store
                                                .projects
                                                .get(&pd)
                                                .and_then(|p| project_status_dot_color(app, p))
                                                .unwrap_or_else(ui::muted_fg)
                                        })
                                    })
                                },
                            )),
                    )),
                )
                .child({
                    let pin_project = pid_menu_pin.clone();
                    let new_project = pid_menu_new.clone();
                    more_actions(
                        &menu_btn_id,
                        view()
                            .w(px(176.0))
                            .gap_1()
                            .child(icon_label_button(
                                "project-more-new-thread",
                                Icon::Plus,
                                "新线程",
                                "在此项目派活开线程",
                                ButtonTone::Quiet,
                                || false,
                                move || store.read(|app| app.is_unpaired()),
                                move || store.start_thread_intent(Some(new_project.clone())),
                            ))
                            .child(icon_label_button(
                                "project-more-pin",
                                Icon::Pin,
                                move || {
                                    if is_pinned.get() {
                                        "取消置顶"
                                    } else {
                                        "置顶项目"
                                    }
                                },
                                "置顶项目在仅看活跃时仍会显示",
                                ButtonTone::Quiet,
                                move || is_pinned.get(),
                                move || store.read(|app| app.is_unpaired()),
                                move || {
                                    store.set_project_pinned(
                                        pin_project.clone(),
                                        !is_pinned.get_untracked(),
                                    )
                                },
                            )),
                    )
                }),
        )
        .child(when(
            move || is_expanded.get() && total_thread_count.get() > 0,
            move || {
                let pmc = pid_more_check.clone();
                let pml = pid_more_label.clone();
                let pmp = pid_more_press.clone();
                let mbid = more_btn_id.clone();
                view()
                    .pl_6()
                    .gap_0p5()
                    .child(each(
                        visible_threads,
                        |t: &ThreadView| t.id.0.clone(),
                        move |th, _| {
                            let lane = th.get_untracked().id;
                            let lane_sel = lane.clone();
                            let lane_unread = lane.clone();
                            let lane_press = lane.clone();
                            let tid = format!("sidebar-thread-{}", lane.0);
                            let unread_tid = format!("sidebar-thread-unread-{}", lane.0);
                            let is_unread = computed(move || {
                                store.read(|app| app.is_thread_unread(&lane_unread))
                            });
                            clickable_row(
                                &tid,
                                move || {
                                    store.read(|app| {
                                        app.active_lane == lane_sel
                                            && matches!(
                                                app.route,
                                                DesktopRoute::Project {
                                                    mode: ProjectMode::Thread,
                                                    ..
                                                }
                                            )
                                    })
                                },
                                move || store.select_thread(lane_press.clone()),
                                view()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .px_2()
                                    .py_1()
                                    .gap_2()
                                    .child(when(
                                        move || th.with(|t| t.relation.is_some()),
                                        || text("↳").text_xs().text_color(ui::muted_fg),
                                    ))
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
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_xs()
                                        .style_when(is_unread, |s| {
                                            s.font_weight(FontWeight::SEMIBOLD)
                                        })
                                        .number_of_lines(1)
                                        .text_color(
                                            move || {
                                                if is_unread.get() {
                                                    ui::fg()
                                                } else {
                                                    ui::muted_fg()
                                                }
                                            },
                                        ),
                                    )
                                    .child(when(
                                        move || th.with(|t| t.children_summary.is_some()),
                                        move || {
                                            text(move || {
                                                th.with(|t| {
                                                    SharedString::from(format!(
                                                        "子 {}",
                                                        t.children_summary
                                                            .unwrap_or_default()
                                                            .total
                                                    ))
                                                })
                                            })
                                            .text_xs()
                                            .text_color(ui::muted_fg)
                                        },
                                    ))
                                    .child(when(
                                        move || is_unread.get(),
                                        move || {
                                            let utid = unread_tid.clone();
                                            unread_count_badge(&utid, "新")
                                        },
                                    ))
                                    .child(when(
                                        move || {
                                            !is_unread.get()
                                                && th.with(|t| {
                                                    t.current_run.is_some()
                                                        || t.children_summary
                                                            .is_some_and(|s| s.active() > 0)
                                                        || matches!(
                                                            t.status,
                                                            ThreadStatus::Running
                                                                | ThreadStatus::Waiting
                                                        )
                                                })
                                        },
                                        move || {
                                            status_dot(move || {
                                                th.with(|t| {
                                                    if t.current_run.is_some()
                                                        || t.status == ThreadStatus::Running
                                                    {
                                                        ui::status_online_color()
                                                    } else {
                                                        ui::status_pending_color()
                                                    }
                                                })
                                            })
                                        },
                                    )),
                            )
                        },
                    ))
                    .child(when(
                        move || {
                            store.read(|app| {
                                app.sidebar_filter.trim().is_empty()
                                    && app
                                        .session
                                        .store
                                        .threads_for_project(&pmc)
                                        .into_iter()
                                        .filter(|t| t.relation.is_none())
                                        .count()
                                        > THREAD_FOLD_LIMIT
                            })
                        },
                        move || {
                            let pl = pml.clone();
                            let pp = pmp.clone();
                            quiet_button(
                                &mbid,
                                move || {
                                    store.read(|app| {
                                        let total = app
                                            .session
                                            .store
                                            .threads_for_project(&pl)
                                            .into_iter()
                                            .filter(|t| t.relation.is_none())
                                            .count();
                                        if app.show_all_threads.contains(&pl) {
                                            SharedString::from("收起线程")
                                        } else {
                                            SharedString::from(format!("全部 {total} 条线程"))
                                        }
                                    })
                                },
                                || false,
                                || false,
                                move || store.toggle_show_all_threads(pp.clone()),
                            )
                        },
                    ))
            },
        ))
}

/// Renders the high-concurrency Direction A v8 left sidebar inside the dock rail.
pub(crate) fn sidebar_view(store: AppStore) -> AnyElement {
    let grouped = computed(move || {
        store.read(|app| {
            app.grouped_projects()
                .into_iter()
                .map(|(g, list)| (g, list.into_iter().cloned().collect::<Vec<_>>()))
                .collect::<Vec<_>>()
        })
    });
    let total_projects = computed(move || store.read(|app| app.session.store.projects.len()));
    let active_counts = computed(move || store.read(active_thread_counts));
    let waiting_count = computed(move || store.read(|app| app.waiting_count()));

    view()
        .flex_1()
        .bg(ui::sidebar_bg)
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .p_3()
                .gap_2p5()
                // 1. Brand header + Light/Dark toggle
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px_1()
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(logo(18.0))
                                .child(
                                    text("UnTread")
                                        .text_base()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(ui::fg),
                                )
                                .child(when(
                                    move || store.read(|app| app.is_demo_mode),
                                    || pill_badge("演示", false),
                                )),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_0p5()
                                // Sun in the dark, moon in the light: the icon names where it goes.
                                .child(when(
                                    move || store.is_effective_dark(),
                                    move || {
                                        icon_button(
                                            "toggle-theme-btn",
                                            Icon::Sun,
                                            "切换日间模式",
                                            || false,
                                            || false,
                                            move || store.toggle_theme(),
                                        )
                                    },
                                ))
                                .child(when(
                                    move || !store.is_effective_dark(),
                                    move || {
                                        icon_button(
                                            "toggle-theme-btn",
                                            Icon::Moon,
                                            "切换夜间模式",
                                            || false,
                                            || false,
                                            move || store.toggle_theme(),
                                        )
                                    },
                                ))
                                .child(icon_button(
                                    "sidebar-collapse-btn",
                                    Icon::Panel,
                                    "收起侧边栏（⌘B）",
                                    || false,
                                    || false,
                                    move || store.toggle_sidebar(),
                                )),
                        ),
                )
                // 2. Search trigger bar (`搜索 ⌘K`) with the quiet `随手记` (`⌘⇧N`) beside it
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(view().flex_1().min_w(px(0.0)).child(clickable_row(
                            "open-cmdk-btn",
                            || false,
                            move || store.open_command_palette(),
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .px_2p5()
                                .py_1p5()
                                .rounded(ui::radius)
                                .border_1()
                                .border_color(ui::border_color)
                                .bg(ui::surface_bg)
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_1p5()
                                        .child(icon(Icon::Search, 13.0, ui::muted_fg))
                                        .child(text("搜索").text_xs().text_color(ui::muted_fg)),
                                )
                                .child(
                                    text("⌘K")
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ui::muted_fg),
                                ),
                        )))
                        .child(quiet_button_with_tooltip(
                            "nav-quick-note",
                            "随手记",
                            "随手记（⌘⇧N）",
                            move || store.quick_note_open.get(),
                            move || store.read(|app| app.is_unpaired()),
                            move || store.open_quick_note(),
                        )),
                )
                // 3. Top-level nav: `今日`, `主对话`, `知识库`
                .child(
                    view()
                        .gap_1()
                        .child(clickable_row(
                            "nav-today",
                            move || {
                                store.read(|app| {
                                    matches!(app.route, DesktopRoute::Today | DesktopRoute::Waiting)
                                })
                            },
                            move || store.open_today(),
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .px_2p5()
                                .py_1p5()
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(icon(Icon::Today, 15.0, ui::muted_fg))
                                        .child(
                                            text("今日")
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ui::fg),
                                        ),
                                )
                                .child(when(
                                    move || waiting_count.get() > 0,
                                    move || {
                                        view()
                                            .test_id("nav-today-badge")
                                            .px_2()
                                            .py_0p5()
                                            .rounded_full()
                                            .bg(ui::status_pending_soft)
                                            .child(
                                                text(move || {
                                                    SharedString::from(format!(
                                                        "{}",
                                                        waiting_count.get()
                                                    ))
                                                })
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ui::status_pending_color),
                                            )
                                    },
                                )),
                        ))
                        .child(clickable_row(
                            "nav-main-chat",
                            move || store.read(|app| matches!(app.route, DesktopRoute::MainChat)),
                            move || store.open_main_chat(),
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .px_2p5()
                                .py_1p5()
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(icon(Icon::Chat, 15.0, ui::muted_fg))
                                        .child(
                                            text(move || store.read(|app| {
                                                let summary = app.session.store.main_thread().and_then(|t| t.children_summary);
                                                SharedString::from(summary.map_or_else(|| "主对话".to_owned(), |s| format!("主对话 · 子 {}", s.total)))
                                            }))
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .style_when(
                                                    move || store.read(|app| app.main_chat_unread()),
                                                    |s| s.font_weight(FontWeight::SEMIBOLD),
                                                )
                                                .text_color(ui::fg),
                                        ),
                                )
                                .child(when(
                                    move || store.read(|app| app.main_chat_unread()),
                                    || unread_count_badge("nav-main-chat-unread", "新回复"),
                                ))
                                .child(when(
                                    move || {
                                        store.read(|app| {
                                            !app.main_chat_unread()
                                                && app.session.store.main_thread().is_some_and(
                                                    |t| {
                                                        t.current_run.is_some()
                                                            || t.status == ThreadStatus::Running
                                                    },
                                                )
                                        })
                                    },
                                    || status_dot(ui::status_online_color),
                                )),
                        ))
                        .child(clickable_row(
                            "nav-knowledge",
                            move || store.read(|app| matches!(app.route, DesktopRoute::Knowledge)),
                            move || store.open_knowledge(),
                            view()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .px_2p5()
                                .py_1p5()
                                .child(icon(Icon::Folder, 15.0, ui::muted_fg))
                                .child(
                                    text("知识库")
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ui::fg),
                                ),
                        ))
                        .child(secondary_navigation(store)),
                )
                // 4. `项目 N` header + `● 运行中 M` quick-jump + `+` add directory
                .child(
                    view()
                        .pt_1()
                        .border_t_1()
                        .border_color(ui::border_color)
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            text(move || {
                                SharedString::from(format!("项目 {}", total_projects.get()))
                            })
                            .px_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::muted_fg),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(ui::controls::anchored_panel(
                                    move || store.read(|app| app.running_popover_open),
                                    move |open| {
                                        if store.read_untracked(|app| app.running_popover_open) != open {
                                            store.toggle_running_popover();
                                        }
                                    },
                                    view()
                                        .test_id("running-popover-btn")
                                        .role(AccessibilityRole::Button)
                                        .label("项目动态")
                                        .focusable(true)
                                        .h(ui::tokens::control_height())
                                        .px_2()
                                        .justify_center()
                                        .rounded(ui::radius)
                                        .hover(|s| s.bg(ui::muted_bg))
                                        .style_when(move || store.read(|app| app.running_popover_open), |s| s.bg(ui::muted_bg))
                                        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || nsh_base::theme().ring))
                                        .child(text(move || {
                                            let (unread, running, review) = active_counts.get();
                                            SharedString::from(match (unread, running, review) {
                                                (0, 0, 0) => "动态".to_owned(),
                                                (0, 0, n) => format!("待复核 {n}"),
                                                (0, n, 0) => format!("运行中 {n}"),
                                                (0, r, v) => format!("动态 {}", r + v),
                                                (n, _, _) => format!("未读 {n}"),
                                            })
                                        }).text_xs().font_weight(FontWeight::MEDIUM).text_color(move || {
                                            if active_counts.get().0 > 0 { ui::status_unread_color() } else { ui::muted_fg() }
                                        })),
                                    running_popover(store),
                                ))
                                .child(icon_button(
                                    "add-project-btn",
                                    Icon::Plus,
                                    "新建项目",
                                    || false,
                                    move || store.read(|app| app.is_unpaired()),
                                    move || store.open_create_project_modal(None),
                                )),
                        ),
                )
                // 5. Filter row (IME-safe keyword filter + `仅看活跃`)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(ime_input_field(
                            "sidebar-filter-input",
                            "找项目或线程…",
                            || false,
                            move || store.read(|app| app.sidebar_filter.clone()),
                            move |val| store.set_sidebar_filter(val.to_owned()),
                            |_| {},
                        ))
                        .child(quiet_button(
                            "sidebar-active-only-btn",
                            "仅看活跃",
                            move || store.read(|app| app.sidebar_active_only),
                            || false,
                            move || store.toggle_sidebar_active_only(),
                        )),
                )
                // 6. Collapsible grouped project tree (12 pt top & bottom edge fades; no hard cut)
                .child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        .mask_linear(deg(180.0), ui::tokens::fade_edge_stops())
                        .child(
                            scroll()
                                .flex_1()
                                .mask_linear(deg(0.0), ui::tokens::fade_edge_stops())
                                .child(
                                    view()
                                        .py_3()
                                        .gap_2()
                            .child(when(
                                move || grouped.with(Vec::is_empty),
                                || {
                                    text("没有匹配的项目或线程")
                                        .px_2()
                                        .py_3()
                                        .text_xs()
                                        .text_color(ui::muted_fg)
                                },
                            ))
                            .child(each(
                                grouped,
                                |(group_name, _): &(String, Vec<ProjectView>)| group_name.clone(),
                                move |group_sig, _| {
                                    let group_name = group_sig.get_untracked().0;
                                    let is_pinned_group = group_name == PINNED_PROJECT_LABEL;
                                    let g_toggle_id = format!("group-toggle-{group_name}");
                                    let g_add_id = format!("group-add-project-{group_name}");
                                    let g_check = group_name.clone();
                                    let g_press = group_name.clone();
                                    let g_add_target = group_name.clone();
                                    let g_label = group_name.clone();

                                    let is_collapsed = computed(move || {
                                        store.read(|app| {
                                            app.sidebar_filter.trim().is_empty()
                                                && app.collapsed_groups.contains(&g_check)
                                        })
                                    });
                                    let proj_list =
                                        computed(move || group_sig.with(|(_, list)| list.clone()));
                                    let group_unread_id = format!("group-unread-{group_name}");
                                    let group_unread = computed(move || {
                                        let ids: Vec<ut_protocol::api::types::ProjectId> = proj_list
                                            .with(|list| list.iter().map(|p| p.id.clone()).collect());
                                        store.read(|app| {
                                            ids.iter()
                                                .map(|pid| app.project_unread_count(pid))
                                                .sum::<usize>()
                                        })
                                    });

                                    view()
                                        .gap_0p5()
                                        .child(
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .gap_0p5()
                                                .child(
                                                    view().flex_1().min_w(px(0.0)).child(
                                                        clickable_row(
                                                            &g_toggle_id,
                                                            || false,
                                                            move || {
                                                                store.toggle_group_collapsed(
                                                                    g_press.clone(),
                                                                )
                                                            },
                                                            view()
                                                                .flex_row()
                                                                .items_center()
                                                                .justify_between()
                                                                .px_1p5()
                                                                .py_1()
                                                                .child(
                                                                    view()
                                                                        .flex_row()
                                                                        .items_center()
                                                                        .gap_1()
                                                                        .child(when(
                                                                            move || {
                                                                                is_collapsed.get()
                                                                            },
                                                                            || {
                                                                                icon(
                                                                                    Icon::ChevronRight,
                                                                                    10.0,
                                                                                    ui::muted_fg,
                                                                                )
                                                                            },
                                                                        ))
                                                                        .child(when(
                                                                            move || {
                                                                                !is_collapsed.get()
                                                                            },
                                                                            || {
                                                                                icon(
                                                                                    Icon::ChevronDown,
                                                                                    10.0,
                                                                                    ui::muted_fg,
                                                                                )
                                                                            },
                                                                        ))
                                                                        .child(when(
                                                                            move || is_pinned_group,
                                                                            || {
                                                                                icon(
                                                                                    Icon::Pin,
                                                                                    10.0,
                                                                                    ui::muted_fg,
                                                                                )
                                                                            },
                                                                        ))
                                                                        .child(
                                                                            text(g_label)
                                                                                .text_xs()
                                                                                .font_weight(
                                                                                    FontWeight::MEDIUM,
                                                                                )
                                                                                .text_color(
                                                                                    ui::muted_fg,
                                                                                ),
                                                                        ),
                                                                )
                                                                .child(
                                                                    view()
                                                                        .flex_row()
                                                                        .items_center()
                                                                        .gap_1p5()
                                                                        .child(when(
                                                                            move || {
                                                                                is_collapsed.get()
                                                                                    && group_unread
                                                                                        .get()
                                                                                        > 0
                                                                            },
                                                                            move || {
                                                                                let guid =
                                                                                    group_unread_id
                                                                                        .clone();
                                                                                unread_count_badge(
                                                                                    &guid,
                                                                                    move || {
                                                                                        SharedString::from(
                                                                                            format!(
                                                                                                "{}",
                                                                                                group_unread
                                                                                                    .get()
                                                                                            ),
                                                                                        )
                                                                                    },
                                                                                )
                                                                            },
                                                                        ))
                                                                        .child(
                                                                            text(move || {
                                                                                SharedString::from(
                                                                                    format!(
                                                                                        "{}",
                                                                                        proj_list
                                                                                            .with(
                                                                                                Vec::len
                                                                                            )
                                                                                    ),
                                                                                )
                                                                            })
                                                                            .text_xs()
                                                                            .text_color(
                                                                                ui::muted_fg,
                                                                            ),
                                                                        ),
                                                                ),
                                                        ),
                                                    ),
                                                )
                                                .child(when(
                                                    move || !is_pinned_group,
                                                    move || {
                                                        let gid = g_add_id.clone();
                                                        let target = g_add_target.clone();
                                                        icon_button(
                                                            &gid,
                                                            Icon::Plus,
                                                            "在此分组下新建项目",
                                                            || false,
                                                            move || store.read(|app| app.is_unpaired()),
                                                            move || {
                                                                store.open_create_project_modal(
                                                                    Some(target.clone()),
                                                                )
                                                            },
                                                        )
                                                    },
                                                )),
                                        )
                                        .child(when(
                                            move || !is_collapsed.get(),
                                            move || {
                                                view().gap_0p5().child(each(
                                                    proj_list,
                                                    |p: &ProjectView| p.id.0.clone(),
                                                    move |proj, _| project_tree_item(store, proj),
                                                ))
                                            },
                                        ))
                                },
                            )),
                    ),
                ),
            ),
        )
        // 7. Bottom persistent Update banner (T3 Code-style) + Seat & Connection capsule
        .child(
            view()
                .p_2p5()
                .border_t_1()
                .border_color(ui::border_color)
                .gap_1()
                .child(when(
                    move || store.read(DesktopAppState::should_show_local_update_banner),
                    move || sidebar_update_banner(store),
                ))
                .child(
                    view().min_w(px(0.0)).child(clickable_row(
                        "nav-seat",
                        move || {
                            store.read(|app| {
                                matches!(app.route, DesktopRoute::Settings(SettingsSection::Seat))
                            })
                        },
                        move || store.open_settings(SettingsSection::Seat),
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .py_1p5()
                            .child(status_dot(move || store.read(seat_dot_color)))
                            .child(
                                view()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(
                                        text(move || {
                                            store.read(|app| {
                                                SharedString::from(format_seat_badge(
                                                    app.session.store.seat.as_ref(),
                                                ))
                                            })
                                        })
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .number_of_lines(1)
                                        .text_color(ui::fg),
                                    )
                                    .child(
                                        text(move || {
                                            SharedString::from(
                                                store.read(|app| app.connection_status_label()),
                                            )
                                        })
                                        .text_xs()
                                        .number_of_lines(1)
                                        .text_color(ui::muted_fg),
                                    ),
                            ),
                    )),
                )
                .child(
                    view().flex_row().items_center().justify_between().gap_1()
                        .child(icon_button(
                            "nav-terminal",
                            Icon::Terminal,
                            "内置终端（⌘J）",
                            move || store.read(|app| app.terminal_open),
                            || false,
                            move || store.toggle_terminal(),
                        ))
                        .child(quiet_button_with_tooltip(
                            "nav-pairing",
                            "配对",
                            "配对与设备",
                            move || {
                                store.read(|app| {
                                    matches!(
                                        app.route,
                                        DesktopRoute::Pairing
                                            | DesktopRoute::Settings(SettingsSection::Pairing)
                                    )
                                })
                            },
                            || false,
                            move || store.open_pairing(),
                        ))
                        .child(quiet_button_with_tooltip(
                            "nav-settings",
                            "设置",
                            "设置（⌘,）",
                            move || {
                                store.read(|app| {
                                    matches!(
                                        app.route,
                                        DesktopRoute::Settings(sec) if sec != SettingsSection::Pairing
                                    )
                                })
                            },
                            || false,
                            move || store.open_settings(SettingsSection::General),
                        )),
                ),
        )
        .into_element()
}

#[cfg(test)]
mod delegate_tests {
    use super::*;
    use ut_protocol::api::{types::LaneId, views::ThreadRelation};

    #[test]
    fn delegate_does_not_take_a_root_slot_or_disappear_in_search() {
        let mut app = DesktopAppState::new_connected_demo();
        let template = app.session.store.main_thread().unwrap().clone();
        let roots: Vec<_> = (0..5)
            .map(|i| ThreadView {
                id: LaneId(format!("th_{i}")),
                ..template.clone()
            })
            .collect();
        for root in &roots {
            app.session
                .store
                .threads
                .insert(root.id.clone(), root.clone());
        }
        let child = ThreadView {
            id: LaneId::from("task:t1"),
            relation: Some(ThreadRelation::Delegate),
            title: Some("检查样例".into()),
            parent_lane: Some(roots[4].id.clone()),
            ..template
        };
        let source = || std::iter::once(&child).chain(&roots).collect();
        assert_eq!(project_rows(&app, source(), false), roots[..4]);
        assert_eq!(project_rows(&app, source(), true), roots);
        app.sidebar_filter = "样例".into();
        assert_eq!(
            project_rows(&app, vec![&child], true),
            std::slice::from_ref(&child)
        );
        app.sidebar_filter.clear();
        app.active_lane = child.id.clone();
        let selected = project_rows(&app, source(), false);
        assert!(selected.contains(&child) && selected.contains(&roots[4]));
        app.active_lane = roots[0].id.clone();
        app.session.store.threads.remove(&roots[4].id);
        assert!(project_rows(&app, source(), false).contains(&child));
    }
}
