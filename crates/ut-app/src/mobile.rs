//! Mobile-first Android shell (`docs/tech/12-rust-migration.md` §5.2).
//!
//! Shares 100% of [`AppStore`], `ut_client::app_state::DesktopAppState`, Noise NK transport,
//! Android Keystore signing, outbox hash-lock confirmation, and streaming Markdown with desktop,
//! wrapped in a single-column touch navigation shell (bottom tabs, stack drill-down into project
//! dossiers & threads, full-screen `活页` sheet, edge-to-edge `safe_area()`, and Android Back).

use nsh_base::button;
use nsh_core::prelude::*;
use ut_client::app_state::{
    DesktopRoute, ProjectMode, ToastTone, WaitingFilter, format_deadline_countdown,
    format_seat_badge, format_thread_status, format_waiting_kind,
};
use ut_client::preferences::{SendShortcut, ThemeMode};
use ut_protocol::api::types::{AgentSlot, ApprovalId, LaneId, OutboxId, ProjectId};
use ut_protocol::api::views::{
    EntityKind, LearningDomainView, OutboxStatus, PatrolStatus, ProjectView, SeatPhase,
    ThreadStatus, ThreadView, WaitingView,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        action_button, bottom_sheet, clickable_row, empty_state, filter_pill, icon_button,
        ime_input_field, pill_badge, quiet_button, segmented_control, settings_group, settings_row,
        status_dot, text_field, toggle_switch,
    },
    icons::{Icon, logo},
    probe::{attach_probe_hooks, note_first_layout},
};
use crate::views::{
    assist::skills_panel,
    inspector::inspector_panel_mobile,
    main_chat::main_chat_view,
    pairing::pairing_panel,
    project::project_workbench_view,
    seat::seat_panel,
    today::today_view,
    waiting::{SnoozeHost, snooze_row},
};

/// How often the mobile UI drains inbound hub frames and write receipts.
const EVENT_PUMP_PERIOD: std::time::Duration = std::time::Duration::from_millis(50);

/// Max threads listed inline per project card before showing an expand button.
const MOBILE_THREAD_PREVIEW_LIMIT: usize = 4;

/// Top-level bottom-bar destinations in the mobile shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MobileTab {
    Today,
    Waiting,
    Projects,
    MainChat,
    Connect,
}

/// Sub-tab inside the mobile `连接` tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectSubTab {
    Pairing,
    Seat,
    Skills,
    Preferences,
}

fn thread_title_or_id(t: &ThreadView) -> String {
    t.title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&t.id.0)
        .to_owned()
}

fn thread_sort_ts(t: &ThreadView) -> i64 {
    t.last_item_at.unwrap_or(t.created_at)
}

fn sanitize_mobile_id(raw: &str) -> String {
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

fn project_dot_color(
    app: &ut_client::app_state::DesktopAppState,
    project: &ProjectView,
) -> AdaptiveColor {
    if project.patrol.status == PatrolStatus::Failed || project.config.error.is_some() {
        return ui::status_danger_color();
    }
    let has_pending = project.outbox_pending > 0
        || app
            .session
            .store
            .outbox_for_project(&project.id)
            .into_iter()
            .any(|o| {
                matches!(
                    o.status,
                    OutboxStatus::QueuedUnsent
                        | OutboxStatus::AwaitingAuth
                        | OutboxStatus::Failed
                        | OutboxStatus::Unknown
                )
            })
        || !app
            .session
            .store
            .waiting_for_project(&project.id)
            .is_empty();
    if has_pending {
        return ui::status_pending_color();
    }
    let has_running = app
        .session
        .store
        .threads_for_project(&project.id)
        .into_iter()
        .any(|t| t.current_run.is_some() || t.status == ThreadStatus::Running);
    if has_running || project.patrol.status == PatrolStatus::Running {
        return ui::status_online_color();
    }
    ui::muted_fg()
}

fn mobile_send_shortcut_label(mode: SendShortcut) -> &'static str {
    match mode {
        SendShortcut::Enter => "回车发送",
        SendShortcut::CmdEnter => "回车换行",
    }
}

fn mobile_send_shortcut_hint(mode: SendShortcut) -> &'static str {
    match mode {
        SendShortcut::Enter => "键盘回车直接发送",
        SendShortcut::CmdEnter => "回车换行，点发送按钮发出",
    }
}

/// Routes an inbound `untread://` URL scheme event to the appropriate mobile tab/route.
///
/// Pairing links only pre-fill the pairing input and jump to `连接 · 配对与钥匙串` for manual
/// confirmation — they never auto-submit device registration.
fn handle_mobile_deep_link(
    raw_url: &str,
    store: AppStore,
    active_tab: Signal<MobileTab>,
    connect_sub: Signal<ConnectSubTab>,
) -> bool {
    let trimmed = raw_url.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("untread") {
        return false;
    }
    let path = rest
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('/');
    let lower = path.to_ascii_lowercase();

    if lower == "pair" || lower.starts_with("pair/") {
        store.close_inspector();
        store.set_pairing_link_input(trimmed.to_owned());
        store.mutate(|app| {
            app.notice = Some("已填入配对链接，请核对后点击「生成设备密钥并配对」".to_owned());
        });
        connect_sub.set(ConnectSubTab::Pairing);
        active_tab.set(MobileTab::Connect);
        store.open_today();
        return true;
    }
    if lower.is_empty() || lower == "today" || lower == "item/personal" {
        store.close_inspector();
        active_tab.set(MobileTab::Today);
        store.open_today();
        return true;
    }
    if lower == "waiting" || lower.starts_with("item/") {
        store.close_inspector();
        active_tab.set(MobileTab::Waiting);
        store.open_waiting();
        return true;
    }
    if matches!(lower.as_str(), "main" | "chat" | "main-chat") {
        store.close_inspector();
        active_tab.set(MobileTab::MainChat);
        store.open_main_chat();
        return true;
    }
    if lower == "connect" {
        store.close_inspector();
        connect_sub.set(ConnectSubTab::Pairing);
        active_tab.set(MobileTab::Connect);
        store.open_today();
        return true;
    }
    if lower == "seat" {
        store.close_inspector();
        connect_sub.set(ConnectSubTab::Seat);
        active_tab.set(MobileTab::Connect);
        store.open_today();
        return true;
    }
    if lower == "projects" {
        store.close_inspector();
        active_tab.set(MobileTab::Projects);
        store.open_today();
        return true;
    }
    if let Some(raw_pid) = path.split_once('/').and_then(|(head, tail)| {
        head.eq_ignore_ascii_case("project")
            .then_some(tail.trim_matches('/'))
            .filter(|id| !id.is_empty())
    }) {
        store.close_inspector();
        let pid = ProjectId(raw_pid.to_owned());
        let exists = store.read_untracked(|app| app.session.store.projects.contains_key(&pid));
        active_tab.set(MobileTab::Projects);
        if exists {
            store.open_project(pid, ProjectMode::Dossier);
        } else {
            store.open_today();
        }
        return true;
    }
    false
}

/// Mobile top navigation header with `safe_area().top` clearance.
fn mobile_top_bar(
    store: AppStore,
    active_tab: Signal<MobileTab>,
    quick_note_open: Signal<bool>,
) -> impl IntoElement {
    let route = computed(move || store.read(|app| app.route.clone()));
    let is_project_dossier = computed(move || {
        matches!(
            route.get(),
            DesktopRoute::Project {
                mode: ProjectMode::Dossier,
                ..
            }
        )
    });
    let is_project_thread = computed(move || {
        matches!(
            route.get(),
            DesktopRoute::Project {
                mode: ProjectMode::Thread,
                ..
            }
        )
    });
    let active_project_name = computed(move || {
        store.read(|app| {
            app.active_project()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "项目".to_owned())
        })
    });
    let active_thread_name = computed(move || {
        store.read(|app| {
            app.active_thread()
                .map(thread_title_or_id)
                .unwrap_or_else(|| "线程".to_owned())
        })
    });
    let is_dark = computed(move || store.is_effective_dark());

    view()
        .test_id("mobile-top-bar")
        .pt(move || safe_area().top)
        .bg(ui::surface_bg)
        .border_b_1()
        .border_color(ui::border_color)
        .child(
            view()
                .h(px(48.0))
                .px_3()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                // Left slot: Back button when drilled in, else UnTread brand mark + tab title.
                .child(when(
                    move || is_project_thread.get(),
                    move || {
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(quiet_button(
                                "mobile-back-to-dossier",
                                "← 档案",
                                || false,
                                || false,
                                move || store.set_project_mode(ProjectMode::Dossier),
                            ))
                            .child(
                                text(move || SharedString::from(active_thread_name.get()))
                                    .test_id("mobile-header-title")
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .number_of_lines(1)
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::fg),
                            )
                    },
                ))
                .child(when(
                    move || is_project_dossier.get(),
                    move || {
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(quiet_button(
                                "mobile-back-to-projects",
                                "← 项目",
                                || false,
                                || false,
                                move || {
                                    active_tab.set(MobileTab::Projects);
                                    store.open_today();
                                },
                            ))
                            .child(
                                text(move || SharedString::from(active_project_name.get()))
                                    .test_id("mobile-header-title")
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .number_of_lines(1)
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::fg),
                            )
                    },
                ))
                .child(when(
                    move || !is_project_dossier.get() && !is_project_thread.get(),
                    move || {
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(logo(18.0))
                            .child(
                                text(move || match active_tab.get() {
                                    MobileTab::Today => SharedString::from("今日"),
                                    MobileTab::Waiting => SharedString::from("等你"),
                                    MobileTab::Projects => SharedString::from("项目"),
                                    MobileTab::MainChat => SharedString::from("主对话"),
                                    MobileTab::Connect => SharedString::from("连接"),
                                })
                                .test_id("mobile-header-title")
                                .flex_shrink(1.0)
                                .min_w(px(0.0))
                                .number_of_lines(1)
                                .text_base()
                                .font_weight(FontWeight::BOLD)
                                .text_color(ui::fg),
                            )
                    },
                ))
                // Right slot: contextual action or seat badge + theme toggle.
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .flex_shrink_0()
                        .child(when(
                            move || is_project_dossier.get(),
                            move || {
                                quiet_button(
                                    "mobile-new-thread-btn",
                                    "+ 派活",
                                    || false,
                                    move || store.read(|app| app.is_unpaired()),
                                    move || {
                                        let pid = store.read_untracked(|app| app.active_project_id());
                                        store.start_thread_intent(pid);
                                    },
                                )
                            },
                        ))
                        .child(when(
                            move || is_project_thread.get(),
                            move || {
                                quiet_button(
                                    "mobile-thread-inspector-btn",
                                    "活页",
                                    move || store.read(|app| app.inspector.is_some()),
                                    || false,
                                    move || store.toggle_inspector_shortcut(),
                                )
                            },
                        ))
                        .child(when(
                            move || !is_project_dossier.get() && !is_project_thread.get(),
                            move || {
                                quiet_button(
                                    "mobile-quick-note-btn",
                                    "+ 记",
                                    move || quick_note_open.get(),
                                    move || store.read(|app| app.is_unpaired()),
                                    move || quick_note_open.set(true),
                                )
                            },
                        ))
                        .child(when(
                            move || !is_project_dossier.get() && !is_project_thread.get(),
                            move || {
                                // Use a compact pill button instead of `clickable_row` (which sets
                                // `w(relative(1.0))`) and cap its width so the theme button always
                                // stays inside 360pt viewports.
                                button()
                                    .test_id("mobile-seat-pill")
                                    .accessibility_label("查看连接与席位状态")
                                    .on_press(move || active_tab.set(MobileTab::Connect))
                                    .max_w(px(136.0))
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .rounded_full()
                                    .active(|s| s.opacity(0.8))
                                    .child(
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .gap_1p5()
                                            .max_w(px(136.0))
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .px_2()
                                            .py_1()
                                            .rounded_full()
                                            .border_1()
                                            .border_color(ui::border_color)
                                            .bg(ui::card_bg)
                                            .child(
                                                view()
                                                    .flex_shrink_0()
                                                    .child(status_dot(move || {
                                                        store.read(seat_dot_color)
                                                    })),
                                            )
                                            .child(
                                                text(move || {
                                                    SharedString::from(store.read(|app| {
                                                        if app.is_unpaired() {
                                                            "未配对".to_owned()
                                                        } else if !app
                                                            .session
                                                            .connection
                                                            .state()
                                                            .is_connected()
                                                        {
                                                            app.connection_status_label()
                                                        } else {
                                                            format_seat_badge(
                                                                app.session.store.seat.as_ref(),
                                                            )
                                                        }
                                                    }))
                                                })
                                                .flex_shrink(1.0)
                                                .min_w(px(0.0))
                                                .number_of_lines(1)
                                                .text_xs()
                                                .text_color(ui::muted_fg),
                                            ),
                                    )
                            },
                        ))
                        .child(when(
                            move || is_dark.get(),
                            move || {
                                icon_button(
                                    "mobile-theme-toggle",
                                    Icon::Sun,
                                    "切换日间模式",
                                    || false,
                                    || false,
                                    move || store.toggle_theme(),
                                )
                            },
                        ))
                        .child(when(
                            move || !is_dark.get(),
                            move || {
                                icon_button(
                                    "mobile-theme-toggle",
                                    Icon::Moon,
                                    "切换夜间模式",
                                    || false,
                                    || false,
                                    move || store.toggle_theme(),
                                )
                            },
                        )),
                ),
        )
}

/// Mobile-first projects & threads directory (`项目` tab).
fn mobile_projects_view(store: AppStore, active_tab: Signal<MobileTab>) -> impl IntoElement {
    let quick_jump = computed(move || {
        store.read(|app| {
            let mut list: Vec<(ThreadView, bool, bool)> = app
                .session
                .store
                .threads
                .values()
                .filter(|t| t.status != ThreadStatus::Archived && t.project_id.is_some())
                .filter_map(|t| {
                    let unread = app.is_thread_unread(&t.id);
                    let running =
                        t.current_run.is_some() || t.status == ThreadStatus::Running;
                    if unread || running {
                        Some((t.clone(), unread, running))
                    } else {
                        None
                    }
                })
                .collect();
            list.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| b.2.cmp(&a.2))
                    .then_with(|| thread_sort_ts(&b.0).cmp(&thread_sort_ts(&a.0)))
            });
            list
        })
    });

    let projects = computed(move || {
        store.read(|app| {
            let q = app.sidebar_filter.trim().to_ascii_lowercase();
            let active_only = app.sidebar_active_only;
            let mut list: Vec<ProjectView> = app
                .session
                .store
                .projects
                .values()
                .filter(|p| {
                    let threads = app.session.store.threads_for_project(&p.id);
                    let has_active = p.outbox_pending > 0
                        || p.patrol.status == PatrolStatus::Running
                        || !app.session.store.waiting_for_project(&p.id).is_empty()
                        || threads.iter().any(|t| {
                            t.current_run.is_some()
                                || t.status == ThreadStatus::Running
                                || app.is_thread_unread(&t.id)
                        });
                    if active_only && !has_active {
                        return false;
                    }
                    if q.is_empty() {
                        return true;
                    }
                    p.name.to_ascii_lowercase().contains(&q)
                        || p.group
                            .as_deref()
                            .is_some_and(|g| g.to_ascii_lowercase().contains(&q))
                        || threads
                            .iter()
                            .any(|t| thread_title_or_id(t).to_ascii_lowercase().contains(&q))
                })
                .cloned()
                .collect();
            list.sort_by(|a, b| a.name.cmp(&b.name));
            list
        })
    });

    scroll().test_id("mobile-projects-view").flex_1().bg(ui::surface_bg).child(
        view()
            .w_full()
            .p_3()
            .gap_3()
            // Search & active-only bar
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        view().flex_1().min_w(px(0.0)).child(ime_input_field(
                            "mobile-project-filter",
                            "筛选项目或线程…",
                            || false,
                            move || store.read(|app| app.sidebar_filter.clone()),
                            move |v: &str| store.set_sidebar_filter(v.to_owned()),
                            |_| {},
                        )),
                    )
                    .child(filter_pill(
                        "mobile-active-only-pill",
                        "仅活跃",
                        move || store.read(|app| app.sidebar_active_only),
                        move || store.toggle_sidebar_active_only(),
                    )),
            )
            // Running / Unread quick-jump strip
            .child(when(
                move || !quick_jump.with(Vec::is_empty),
                move || {
                    view()
                        .test_id("mobile-quick-jump")
                        .p_3()
                        .gap_2()
                        .rounded(px(ui::tokens::CORNER_GROUP))
                        .border_curve(BorderCurve::Continuous)
                        .border_1()
                        .border_color(ui::tokens::subtle_edge)
                        .bg(ui::card_bg)
                        .child(
                            text("新回复 · 运行中")
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::muted_fg),
                        )
                        .child(each(
                            quick_jump,
                            |(t, _, _)| t.id.0.clone(),
                            move |row_sig, _| {
                                let lane_id = row_sig.with_untracked(|(t, _, _)| t.id.clone());
                                let row_tid = format!(
                                    "mobile-jump-{}",
                                    sanitize_mobile_id(&lane_id.0)
                                );
                                clickable_row(
                                    &row_tid,
                                    || false,
                                    move || {
                                        if let Some(p) =
                                            row_sig.with_untracked(|(t, _, _)| t.project_id.clone())
                                        {
                                            active_tab.set(MobileTab::Projects);
                                            store.open_project(p, ProjectMode::Thread);
                                        }
                                        store.select_thread(lane_id.clone());
                                    },
                                    view()
                                        .w_full()
                                        .min_h(px(40.0))
                                        .px_2()
                                        .py_1p5()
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
                                                .child(status_dot(move || {
                                                    if row_sig.with(|(_, unread, _)| *unread) {
                                                        ui::status_pending_color()
                                                    } else {
                                                        ui::status_online_color()
                                                    }
                                                }))
                                                .child(
                                                    text(move || {
                                                        row_sig.with(|(t, _, _)| {
                                                            SharedString::from(thread_title_or_id(t))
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
                                        .child(when(
                                            move || row_sig.with(|(_, unread, _)| *unread),
                                            || pill_badge("新回复", true),
                                        ))
                                        .child(when(
                                            move || row_sig.with(|(_, unread, _)| !*unread),
                                            move || {
                                                pill_badge(
                                                    move || {
                                                        SharedString::from(
                                                            if row_sig
                                                                .with(|(_, _, running)| *running)
                                                            {
                                                                "运行中"
                                                            } else {
                                                                "活跃"
                                                            },
                                                        )
                                                    },
                                                    false,
                                                )
                                            },
                                        )),
                                )
                            },
                        ))
                },
            ))
            // Empty state when no projects match
            .child(when(
                move || projects.with(Vec::is_empty),
                || empty_state("暂无匹配项目"),
            ))
            // Project cards
            .child(each(
                projects,
                |p: &ProjectView| p.id.0.clone(),
                move |p_sig, _| mobile_project_card(store, active_tab, p_sig),
            )),
    )
}

fn mobile_project_card(
    store: AppStore,
    active_tab: Signal<MobileTab>,
    project: ReadSignal<ProjectView>,
) -> impl IntoElement {
    let pid = project.with_untracked(|p| p.id.clone());
    let pid_open = pid.clone();
    let pid_threads = pid.clone();
    let pid_unread = pid.clone();
    let pid_dot = pid.clone();
    let pid_expand = pid.clone();
    let pid_more = pid.clone();
    let card_tid = format!("mobile-project-card-{}", sanitize_mobile_id(&pid.0));
    let open_tid = format!("mobile-project-open-{}", sanitize_mobile_id(&pid.0));

    let threads = computed(move || {
        store.read(|app| {
            let mut list: Vec<ThreadView> = app
                .session
                .store
                .threads_for_project(&pid_threads)
                .into_iter()
                .filter(|t| t.status != ThreadStatus::Archived)
                .cloned()
                .collect();
            list.sort_by_key(|a| std::cmp::Reverse(thread_sort_ts(a)));
            list
        })
    });
    let show_all = computed(move || store.read(|app| app.show_all_threads.contains(&pid_expand)));
    let visible_threads = computed(move || {
        let all = threads.get();
        if show_all.get() || all.len() <= MOBILE_THREAD_PREVIEW_LIMIT {
            all
        } else {
            all.into_iter().take(MOBILE_THREAD_PREVIEW_LIMIT).collect()
        }
    });
    let unread_count = computed(move || store.read(|app| app.project_unread_count(&pid_unread)));
    let group_name = computed(move || {
        project.with(|p| {
            p.group
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
    });

    view()
        .test_id(&card_tid)
        .rounded(px(ui::tokens::CORNER_GROUP))
        .border_curve(BorderCurve::Continuous)
        .border_1()
        .border_color(ui::tokens::subtle_edge)
        .bg(ui::card_bg)
        .overflow_hidden()
        // Tappable project header -> Project Dossier
        .child(clickable_row(
            &open_tid,
            || false,
            move || {
                active_tab.set(MobileTab::Projects);
                store.open_project(pid_open.clone(), ProjectMode::Dossier);
            },
            view()
                .w_full()
                .min_h(px(52.0))
                .px_3p5()
                .py_3()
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
                        .child(status_dot(move || {
                            store.read(|app| {
                                app.session
                                    .store
                                    .projects
                                    .get(&pid_dot)
                                    .map(|p| project_dot_color(app, p))
                                    .unwrap_or_else(ui::muted_fg)
                            })
                        }))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap_0p5()
                                .child(
                                    text(move || {
                                        project.with(|p| SharedString::from(p.name.clone()))
                                    })
                                    .number_of_lines(1)
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::fg),
                                )
                                .child(when(
                                    move || group_name.with(Option::is_some),
                                    move || {
                                        text(move || {
                                            SharedString::from(
                                                group_name.get().unwrap_or_default(),
                                            )
                                        })
                                        .number_of_lines(1)
                                        .text_xs()
                                        .text_color(ui::muted_fg)
                                    },
                                )),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .flex_shrink_0()
                        .child(when(
                            move || unread_count.get() > 0,
                            move || {
                                pill_badge(
                                    move || SharedString::from(format!("未读 {}", unread_count.get())),
                                    true,
                                )
                            },
                        ))
                        .child(when(
                            move || project.with(|p| p.outbox_pending > 0),
                            move || {
                                pill_badge(
                                    move || {
                                        SharedString::from(format!(
                                            "待批 {}",
                                            project.with(|p| p.outbox_pending)
                                        ))
                                    },
                                    true,
                                )
                            },
                        ))
                        .child(text("档案 ›").text_xs().text_color(ui::muted_fg)),
                ),
        ))
        // Inline thread list
        .child(when(
            move || !visible_threads.with(Vec::is_empty),
            move || {
                let pid_row = pid.clone();
                view()
                    .border_t_1()
                    .border_color(ui::border_color)
                    .px_2()
                    .py_1()
                    .gap_0p5()
                    .child(each(
                        visible_threads,
                        |t: &ThreadView| t.id.0.clone(),
                        move |t_sig, _| {
                            let lane_id: LaneId = t_sig.with_untracked(|t| t.id.clone());
                            let lane_check = lane_id.clone();
                            let p_for_click = pid_row.clone();
                            let thread_tid = format!(
                                "mobile-thread-{}",
                                sanitize_mobile_id(&lane_id.0)
                            );
                            let is_unread =
                                computed(move || store.read(|app| app.is_thread_unread(&lane_check)));
                            let is_running = computed(move || {
                                t_sig.with(|t| {
                                    t.current_run.is_some() || t.status == ThreadStatus::Running
                                })
                            });

                            clickable_row(
                                &thread_tid,
                                || false,
                                move || {
                                    active_tab.set(MobileTab::Projects);
                                    store.open_project(p_for_click.clone(), ProjectMode::Thread);
                                    store.select_thread(lane_id.clone());
                                },
                                view()
                                    .w_full()
                                    .min_h(px(40.0))
                                    .px_2()
                                    .py_1p5()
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
                                            .child(status_dot(move || {
                                                if is_unread.get() {
                                                    ui::status_pending_color()
                                                } else if is_running.get() {
                                                    ui::status_online_color()
                                                } else {
                                                    ui::muted_fg()
                                                }
                                            }))
                                            .child(
                                                text(move || {
                                                    t_sig.with(|t| {
                                                        SharedString::from(thread_title_or_id(t))
                                                    })
                                                })
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .number_of_lines(1)
                                                .text_sm()
                                                .text_color(ui::fg),
                                            ),
                                    )
                                    .child(
                                        text(move || {
                                            if is_unread.get() {
                                                SharedString::from("新回复")
                                            } else {
                                                t_sig.with(|t| {
                                                    SharedString::from(format_thread_status(
                                                        t.status,
                                                    ))
                                                })
                                            }
                                        })
                                        .text_xs()
                                        .text_color(move || {
                                            if is_unread.get() {
                                                ui::status_pending_color()
                                            } else {
                                                ui::muted_fg()
                                            }
                                        }),
                                    ),
                            )
                        },
                    ))
                    .child(when(
                        move || threads.with(Vec::len) > MOBILE_THREAD_PREVIEW_LIMIT,
                        {
                            let pid_outer = pid_more.clone();
                            move || {
                                let pid_btn = pid_outer.clone();
                                let expand_tid = format!(
                                    "mobile-expand-threads-{}",
                                    sanitize_mobile_id(&pid_btn.0)
                                );
                                view().px_2().py_1().child(quiet_button(
                                    &expand_tid,
                                    move || {
                                        if show_all.get() {
                                            SharedString::from("收起线程")
                                        } else {
                                            SharedString::from(format!(
                                                "展开全部 {} 条线程",
                                                threads.with(Vec::len)
                                            ))
                                        }
                                    },
                                    || false,
                                    || false,
                                    move || store.toggle_show_all_threads(pid_btn.clone()),
                                ))
                            }
                        },
                    ))
            },
        ))
}

/// Mobile `连接` tab: Pairing / Android Keystore, Seat & Nodes, Skills, and Preferences.
fn mobile_connect_view(store: AppStore, sub: Signal<ConnectSubTab>) -> impl IntoElement {
    view()
        .test_id("mobile-connect-view")
        .flex_1()
        .bg(ui::surface_bg)
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(ui::border_color)
                .child(filter_pill(
                    "mobile-connect-pairing",
                    "配对与钥匙串",
                    move || sub.get() == ConnectSubTab::Pairing,
                    move || sub.set(ConnectSubTab::Pairing),
                ))
                .child(filter_pill(
                    "mobile-connect-seat",
                    "席位与节点",
                    move || sub.get() == ConnectSubTab::Seat,
                    move || sub.set(ConnectSubTab::Seat),
                ))
                .child(filter_pill(
                    "mobile-connect-skills",
                    "技能",
                    move || sub.get() == ConnectSubTab::Skills,
                    move || sub.set(ConnectSubTab::Skills),
                ))
                .child(filter_pill(
                    "mobile-connect-prefs",
                    "偏好",
                    move || sub.get() == ConnectSubTab::Preferences,
                    move || {
                        sub.set(ConnectSubTab::Preferences);
                        store.refresh_sources_status();
                    },
                )),
        )
        .child(when(
            move || sub.get() == ConnectSubTab::Pairing,
            move || pairing_panel(store, true),
        ))
        .child(when(
            move || sub.get() == ConnectSubTab::Seat,
            move || seat_panel(store, true),
        ))
        .child(when(
            move || sub.get() == ConnectSubTab::Skills,
            move || skills_panel(store),
        ))
        .child(when(
            move || sub.get() == ConnectSubTab::Preferences,
            move || mobile_preferences_panel(store),
        ))
}

/// Single-column touch-friendly mobile `等你 N` inbox (approvals, outbox, asks, 3-tier snooze).
fn mobile_waiting_view(store: AppStore, active_tab: Signal<MobileTab>) -> impl IntoElement {
    let filter = computed(move || store.read(|app| app.waiting_filter));
    let items = computed(move || {
        store.read(|app| {
            app.filtered_waiting()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    view()
        .test_id("mobile-waiting-view")
        .flex_1()
        .min_h(px(0.0))
        .bg(ui::surface_bg)
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(ui::border_color)
                .child(filter_pill(
                    "mobile-waiting-filter-all",
                    WaitingFilter::All.label(),
                    move || filter.get() == WaitingFilter::All,
                    move || store.set_waiting_filter(WaitingFilter::All),
                ))
                .child(filter_pill(
                    "mobile-waiting-filter-approvals",
                    WaitingFilter::ApprovalsAndOutbox.label(),
                    move || filter.get() == WaitingFilter::ApprovalsAndOutbox,
                    move || store.set_waiting_filter(WaitingFilter::ApprovalsAndOutbox),
                ))
                .child(filter_pill(
                    "mobile-waiting-filter-asks",
                    WaitingFilter::AsksAndGlances.label(),
                    move || filter.get() == WaitingFilter::AsksAndGlances,
                    move || store.set_waiting_filter(WaitingFilter::AsksAndGlances),
                ))
                .child(filter_pill(
                    "mobile-waiting-filter-reviews",
                    WaitingFilter::ReviewsAndDeliveries.label(),
                    move || filter.get() == WaitingFilter::ReviewsAndDeliveries,
                    move || store.set_waiting_filter(WaitingFilter::ReviewsAndDeliveries),
                )),
        )
        .child(
            scroll()
                .test_id("mobile-waiting-list")
                .flex_1()
                .child(
                    view()
                        .px_3()
                        .py_3()
                        .gap_2p5()
                        .child(when(
                            move || items.with(Vec::is_empty),
                            || empty_state("当前分类暂无等你处理的事项"),
                        ))
                        .child(each(
                            items,
                            |w: &WaitingView| w.id.clone(),
                            move |w, _| {
                                let w_id = w.get_untracked().id;
                                let card_tid = format!("mobile-waiting-card-{}", sanitize_mobile_id(&w_id));
                                let open_tid = format!("mobile-waiting-open-{}", sanitize_mobile_id(&w_id));
                                let approval_id = w.with_untracked(|x| {
                                    (x.target.entity == EntityKind::Approval)
                                        .then(|| ApprovalId(x.target.id.clone()))
                                });
                                let w_open = w;
                                let open_item = move || {
                                    let snap = w_open.get_untracked();
                                    store.select_waiting_item(snap.id.clone());
                                    match snap.target.entity {
                                        EntityKind::Outbox => {
                                            store.open_outbox_inspector(OutboxId(snap.target.id));
                                        }
                                        EntityKind::Approval => {
                                            let aid = ApprovalId(snap.target.id);
                                            let linked_outbox = store.read_untracked(|app| {
                                                app.session
                                                    .store
                                                    .approvals
                                                    .get(&aid)
                                                    .and_then(|a| a.outbox_id.clone())
                                            });
                                            if let Some(ob) = linked_outbox {
                                                store.open_outbox_inspector(ob);
                                            } else {
                                                store.open_approval_inspector(aid);
                                            }
                                        }
                                        EntityKind::Seat => {
                                            active_tab.set(MobileTab::Connect);
                                            store.open_seat();
                                        }
                                        _ => {
                                            if let Some(lane) = snap.lane {
                                                store.select_thread(lane);
                                            }
                                        }
                                    }
                                };

                                view()
                                    .test_id(&card_tid)
                                    .p_3()
                                    .gap_2()
                                    .rounded(px(ui::tokens::CORNER_GROUP))
                                    .border_curve(BorderCurve::Continuous)
                                    .border_1()
                                    .border_color(ui::tokens::subtle_edge)
                                    .bg(ui::card_bg)
                                    .child(clickable_row(
                                        &open_tid,
                                        || false,
                                        open_item,
                                        view()
                                            .w_full()
                                            .gap_1p5()
                                            .child(
                                                view()
                                                    .flex_row()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(pill_badge(
                                                        move || {
                                                            w.with(|x| {
                                                                SharedString::from(format_waiting_kind(
                                                                    x.kind,
                                                                ))
                                                            })
                                                        },
                                                        true,
                                                    ))
                                                    .child(when(
                                                        move || w.with(|x| x.due_at.is_some()),
                                                        move || {
                                                            pill_badge(
                                                                move || {
                                                                    w.with(|x| {
                                                                        let now = std::time::SystemTime::now()
                                                                            .duration_since(
                                                                                std::time::UNIX_EPOCH,
                                                                            )
                                                                            .map_or(0, |d| {
                                                                                d.as_millis() as i64
                                                                            });
                                                                        SharedString::from(
                                                                            x.due_at
                                                                                .map(|due| {
                                                                                    format_deadline_countdown(
                                                                                        due,
                                                                                        now,
                                                                                        x.silent_consent,
                                                                                    )
                                                                                })
                                                                                .unwrap_or_default(),
                                                                        )
                                                                    })
                                                                },
                                                                false,
                                                            )
                                                        },
                                                    )),
                                            )
                                            .child(
                                                text(move || {
                                                    w.with(|x| SharedString::from(x.title.clone()))
                                                })
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ui::fg),
                                            )
                                            .child(when(
                                                move || {
                                                    w.with(|x| {
                                                        x.detail
                                                            .as_deref()
                                                            .is_some_and(|d| !d.trim().is_empty())
                                                    })
                                                },
                                                move || {
                                                    text(move || {
                                                        w.with(|x| {
                                                            SharedString::from(
                                                                x.detail
                                                                    .clone()
                                                                    .unwrap_or_default(),
                                                            )
                                                        })
                                                    })
                                                    .text_xs()
                                                    .text_color(ui::muted_fg)
                                                },
                                            )),
                                    ))
                                    .child(when(
                                        {
                                            let has_appr = approval_id.is_some();
                                            move || has_appr
                                        },
                                        {
                                            let aid_opt = approval_id.clone();
                                            move || {
                                                snooze_row(
                                                    store,
                                                    aid_opt.clone().unwrap(),
                                                    SnoozeHost::Waiting,
                                                )
                                            }
                                        },
                                    ))
                            },
                        )),
                ),
        )
}

/// 3-second `随手记` & Android `ACTION_SEND` share-ingress sheet (`12 §5.2`, `DESIGN §读5.3`).
fn mobile_quick_note_sheet(
    store: AppStore,
    active_tab: Signal<MobileTab>,
    quick_note_open: Signal<bool>,
    quick_note_draft: Signal<String>,
    share_ingress_active: Signal<bool>,
) -> impl IntoElement {
    let can_submit = computed(move || {
        !quick_note_draft.with(|s| s.trim().is_empty()) && !store.read(|app| app.is_unpaired())
    });

    view()
        .flex_1()
        .bg(ui::surface_bg)
        .child(
            view()
                .h(px(48.0))
                .px_3()
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(ui::border_color)
                .child(
                    text(move || {
                        if share_ingress_active.get() {
                            SharedString::from("系统分享入站")
                        } else {
                            SharedString::from("3 秒随手记")
                        }
                    })
                    .test_id("mobile-quick-note-title")
                    .text_base()
                    .font_weight(FontWeight::BOLD)
                    .text_color(ui::fg),
                )
                .child(quiet_button(
                    "mobile-quick-note-close-btn",
                    "取消",
                    || false,
                    || false,
                    move || {
                        store.mutate(|app| app.dismiss_shared_ingress());
                        quick_note_draft.set(String::new());
                        share_ingress_active.set(false);
                        quick_note_open.set(false);
                    },
                )),
        )
        .child(
            view()
                .flex_1()
                .p_4()
                .gap_3()
                .child(
                    text(move || {
                        if share_ingress_active.get() {
                            SharedString::from(
                                "从其他应用分享的内容，可存为随手记，或直接发到主对话。",
                            )
                        } else {
                            SharedString::from("记一句此刻的想法、体感或灵感。")
                        }
                    })
                    .text_xs()
                    .text_color(ui::muted_fg),
                )
                .child(text_field(
                    "mobile-quick-note-input",
                    "此刻想记下什么…",
                    true,
                    move || quick_note_draft.get(),
                    move |v| quick_note_draft.set(v.to_owned()),
                ))
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(action_button(
                            "mobile-quick-note-save-btn",
                            "存为随手记",
                            true,
                            move || !can_submit.get(),
                            move || {
                                let body = quick_note_draft.get_untracked().trim().to_owned();
                                if body.is_empty() {
                                    return;
                                }
                                let ok = store.mutate(|app| {
                                    app.dismiss_shared_ingress();
                                    app.add_life_note(
                                        body,
                                        Some(LearningDomainView::Personal),
                                        Some("android".to_owned()),
                                        None,
                                    )
                                });
                                if ok {
                                    quick_note_draft.set(String::new());
                                    share_ingress_active.set(false);
                                    quick_note_open.set(false);
                                }
                            },
                        ))
                        .child(action_button(
                            "mobile-share-to-main-btn",
                            "发到主对话",
                            false,
                            move || !can_submit.get(),
                            move || {
                                let body = quick_note_draft.get_untracked().trim().to_owned();
                                if body.is_empty() {
                                    return;
                                }
                                let ok = store.mutate(|app| {
                                    app.dismiss_shared_ingress();
                                    app.send_text_to_main_chat(body)
                                });
                                if ok {
                                    quick_note_draft.set(String::new());
                                    share_ingress_active.set(false);
                                    quick_note_open.set(false);
                                    active_tab.set(MobileTab::MainChat);
                                }
                            },
                        )),
                ),
        )
}

/// Mobile `连接 · 偏好`: the device preferences worth having on a phone (theme, send key, FCM push)
/// and a one-tap external sources sync; the full workspace stays on desktop Settings.
fn mobile_preferences_panel(store: AppStore) -> impl IntoElement {
    let syncing = computed(move || store.read(|app| app.sources_syncing));
    scroll().test_id("mobile-prefs-panel").flex_1().child(
        view()
            .px_3()
            .py_3()
            .gap_4()
            .child(settings_group(
                "mobile-prefs-appearance",
                "外观与输入",
                vec![
                    settings_row(
                        "mobile-prefs-theme-row",
                        "主题",
                        "跟随系统，或固定浅色 / 深色",
                        segmented_control(
                            "mobile-prefs-theme",
                            ThemeMode::ALL.iter().map(|m| (m.id(), m.label())).collect(),
                            move || store.read(|app| app.preferences.theme_mode.id()),
                            move |id| {
                                if let Some(m) = ThemeMode::ALL.into_iter().find(|m| m.id() == id) {
                                    store.set_theme_mode(m);
                                }
                            },
                        ),
                    ),
                    settings_row(
                        "mobile-prefs-send-row",
                        "发送键",
                        move || {
                            SharedString::from(store.read(|app| {
                                mobile_send_shortcut_hint(app.preferences.send_shortcut)
                            }))
                        },
                        segmented_control(
                            "mobile-prefs-send",
                            SendShortcut::ALL
                                .iter()
                                .map(|m| (m.id(), mobile_send_shortcut_label(*m)))
                                .collect(),
                            move || store.read(|app| app.preferences.send_shortcut.id()),
                            move |id| {
                                if let Some(m) =
                                    SendShortcut::ALL.into_iter().find(|m| m.id() == id)
                                {
                                    store.set_send_shortcut(m);
                                }
                            },
                        ),
                    ),
                ],
            ))
            .child(settings_group(
                "mobile-prefs-push",
                "手机通知（FCM）",
                vec![settings_row(
                    "mobile-prefs-push-row",
                    "接收手机推送",
                    move || {
                        store.read(|app| {
                            SharedString::from(if !app.preferences.mobile_push_enabled {
                                "默认关闭；开启后先探测主端 FCM 状态，私人内容仅提示「有一条私人的」"
                                    .to_owned()
                            } else if app.fcm_token_updating {
                                "正在与主端同步推送状态…".to_owned()
                            } else if app.fcm_server_enabled == Some(false) {
                                "主端未开启 FCM（将保持飞书与应用内「等你」提醒，不申请系统推送权限）"
                                    .to_owned()
                            } else if app.fcm_token_registered {
                                "已启用并注册本机令牌（私人推送仅提示「有一条私人的」）".to_owned()
                            } else {
                                "已开启，等待主端确认 FCM 可用性".to_owned()
                            })
                        })
                    },
                    toggle_switch(
                        "mobile-prefs-push-toggle",
                        "切换手机推送通知",
                        move || store.read(|app| app.preferences.mobile_push_enabled),
                        move |next| store.mutate(|app| app.set_mobile_push_enabled(next)),
                    ),
                )],
            ))
            .child(settings_group(
                "mobile-prefs-sources",
                "外部数据源",
                vec![settings_row(
                    "mobile-prefs-sources-row",
                    "邮件、Git 与插件",
                    move || {
                        store.read(|app| {
                            SharedString::from(if app.sources_loading && app.sources_status.is_none() {
                                "正在读取同步状态…".to_owned()
                            } else if let Some(err) = &app.sources_error {
                                format!("读取异常：{err}")
                            } else {
                                match &app.sources_status {
                                    None => "还没有读取到同步状态".to_owned(),
                                    Some(r) if r.config_error.is_some() => {
                                        format!(
                                            "配置有误：{}",
                                            r.config_error.as_deref().unwrap_or("")
                                        )
                                    }
                                    Some(r) if !r.configured => "未配置外部数据源".to_owned(),
                                    Some(r) => {
                                        let enabled =
                                            r.sources.iter().filter(|s| s.enabled).count();
                                        let failing = r
                                            .sources
                                            .iter()
                                            .filter(|s| {
                                                s.enabled && s.last_run_at.is_some() && !s.ok
                                            })
                                            .count();
                                        if failing > 0 {
                                            format!("{enabled} 个数据源 · {failing} 项异常")
                                        } else {
                                            format!("{enabled} 个数据源 · 全部正常")
                                        }
                                    }
                                }
                            })
                        })
                    },
                    action_button(
                        "mobile-prefs-sync-btn",
                        move || {
                            SharedString::from(if syncing.get() {
                                "同步中…"
                            } else {
                                "立即同步"
                            })
                        },
                        true,
                        move || syncing.get() || store.read(|app| app.is_unpaired()),
                        move || store.sync_sources_now(None),
                    ),
                )],
            )),
    )
}

/// Single bottom tab button with >= 48pt touch height.
fn bottom_tab_item(
    test_id: &'static str,
    label: &'static str,
    selected: impl Fn() -> bool + Copy + 'static,
    badge: impl Fn() -> Option<String> + Copy + 'static,
    dot_color: impl Fn() -> Option<AdaptiveColor> + Copy + 'static,
    on_tap: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let selected_memo = computed(selected);
    button()
        .test_id(test_id)
        .flex_1()
        .min_h(px(52.0))
        .py_1p5()
        .items_center()
        .justify_center()
        .gap_0p5()
        .on_press(on_tap)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_center()
                .gap_1()
                .child(
                    text(label)
                        .text_sm()
                        .font_weight(FontWeight::NORMAL)
                        .style_when(selected_memo, |s| s.font_weight(FontWeight::SEMIBOLD))
                        .text_color(move || if selected() { ui::fg() } else { ui::muted_fg() }),
                )
                .child(when(
                    move || badge().is_some(),
                    move || {
                        view()
                            .px_1p5()
                            .py_0p5()
                            .rounded_full()
                            .bg(ui::status_pending_color)
                            .child(
                                text(move || SharedString::from(badge().unwrap_or_default()))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::surface_bg),
                            )
                    },
                ))
                .child(when(
                    move || badge().is_none() && dot_color().is_some(),
                    move || {
                        status_dot(move || dot_color().unwrap_or_else(ui::muted_fg))
                    },
                )),
        )
        .child(
            view()
                .w(px(20.0))
                .h(px(2.0))
                .rounded_full()
                .bg(move || {
                    if selected() {
                        ui::fg()
                    } else {
                        AdaptiveColor::new(rgba(0x0000_0000), rgba(0x0000_0000))
                    }
                }),
        )
}

/// Persistent mobile bottom navigation bar (`今日` · `等你` · `项目` · `主对话` · `连接`).
fn mobile_bottom_bar(store: AppStore, active_tab: Signal<MobileTab>) -> impl IntoElement {
    let waiting_count = computed(move || store.read(|app| app.waiting_count()));
    let project_unread = computed(move || {
        store.read(|app| {
            app.session
                .store
                .projects
                .keys()
                .map(|id| app.project_unread_count(id))
                .sum::<usize>()
        })
    });
    let main_unread = computed(move || {
        store.read(|app| {
            app.session
                .store
                .main_thread()
                .is_some_and(|t| app.is_thread_unread(&t.id))
        })
    });

    view()
        .test_id("mobile-bottom-bar")
        .pb(move || safe_area().bottom)
        .bg(ui::sidebar_bg)
        .border_t_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_row()
                .items_center()
                .child(bottom_tab_item(
                    "mobile-tab-today",
                    "今日",
                    move || active_tab.get() == MobileTab::Today,
                    || None,
                    || None,
                    move || {
                        if active_tab.get_untracked() == MobileTab::Connect {
                            store.dismiss_notice();
                        }
                        active_tab.set(MobileTab::Today);
                        store.open_today();
                    },
                ))
                .child(bottom_tab_item(
                    "mobile-tab-waiting",
                    "等你",
                    move || active_tab.get() == MobileTab::Waiting,
                    move || {
                        let n = waiting_count.get();
                        (n > 0).then(|| n.to_string())
                    },
                    || None,
                    move || {
                        if active_tab.get_untracked() == MobileTab::Connect {
                            store.dismiss_notice();
                        }
                        active_tab.set(MobileTab::Waiting);
                        store.open_waiting();
                    },
                ))
                .child(bottom_tab_item(
                    "mobile-tab-projects",
                    "项目",
                    move || active_tab.get() == MobileTab::Projects,
                    move || {
                        let n = project_unread.get();
                        (n > 0).then(|| n.to_string())
                    },
                    || None,
                    move || {
                        if active_tab.get_untracked() == MobileTab::Connect {
                            store.dismiss_notice();
                        }
                        active_tab.set(MobileTab::Projects);
                        store.open_today();
                    },
                ))
                .child(bottom_tab_item(
                    "mobile-tab-main-chat",
                    "主对话",
                    move || active_tab.get() == MobileTab::MainChat,
                    || None,
                    move || main_unread.get().then(ui::status_pending_color),
                    move || {
                        if active_tab.get_untracked() == MobileTab::Connect {
                            store.dismiss_notice();
                        }
                        active_tab.set(MobileTab::MainChat);
                        store.open_main_chat();
                    },
                ))
                .child(bottom_tab_item(
                    "mobile-tab-connect",
                    "连接",
                    move || active_tab.get() == MobileTab::Connect,
                    || None,
                    move || Some(store.read(seat_dot_color)),
                    move || {
                        active_tab.set(MobileTab::Connect);
                        store.open_today();
                    },
                )),
        )
}

fn mobile_toast_overlay(store: AppStore) -> impl IntoElement {
    view()
        .test_id("toast-banner")
        .absolute()
        .bottom(move || safe_area().bottom + px(62.0))
        .left_3()
        .right_3()
        .z_index(50)
        .flex_row()
        .items_center()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        .child(status_dot(move || {
            store.read(|app| match app.toast.as_ref().map(|t| t.tone) {
                Some(ToastTone::Positive) => ui::status_online_color(),
                Some(ToastTone::Pending) => ui::status_pending_color(),
                Some(ToastTone::Danger) => ui::status_danger_color(),
                _ => ui::muted_fg(),
            })
        }))
        .child(
            text(move || {
                store.read(|app| {
                    SharedString::from(
                        app.toast
                            .as_ref()
                            .map(|t| t.text.clone())
                            .unwrap_or_default(),
                    )
                })
            })
            .test_id("toast-text")
            .flex_1()
            .min_w(px(0.0))
            .text_xs()
            .text_color(ui::fg),
        )
        .child(icon_button(
            "toast-dismiss-btn",
            Icon::Close,
            "关闭提示",
            || false,
            || false,
            move || store.dismiss_toast(),
        ))
}

/// Mobile root view mounted directly on Android (no desktop `app_window()`).
pub(crate) fn mobile_shell(show_demo_controls: bool) -> impl IntoElement {
    let store = AppStore::startup(show_demo_controls);
    mobile_shell_with_store(store)
}

pub(crate) fn mobile_shell_with_store(store: AppStore) -> impl IntoElement {
    provide_context(store);
    set_interval(EVENT_PUMP_PERIOD, move || store.poll_events());
    on_key_with(
        "mod+enter",
        KeyOptions {
            when: nsh_core::keymap::When::Always,
            ..Default::default()
        },
        move |_| {
            let _ = ui::composer::submit_focused_field();
        },
    );

    let initial_tab = store.read_untracked(|app| {
        if app.is_unpaired() && !app.is_demo_mode {
            MobileTab::Connect
        } else {
            MobileTab::Today
        }
    });
    let active_tab = signal(initial_tab);
    let connect_sub = signal(ConnectSubTab::Pairing);
    let quick_note_open = signal(false);
    let quick_note_draft = signal(String::new());
    let share_ingress_active = signal(false);

    // Handle `untread://` URL scheme launches & warm deep links (`nsh.json` `"schemes": ["untread"]`).
    spawn(async move {
        loop {
            let url = next_url_scheme_open().await;
            handle_mobile_deep_link(&url, store, active_tab, connect_sub);
        }
    });

    // Consume pending Android `ACTION_SEND` payload ONCE so subsequent `rev` bumps / hub frames
    // never overwrite the user's edits inside the sheet.
    effect(move || {
        if store.read(|app| app.shared_ingress_draft.is_some())
            && let Some(shared) = store.mutate(|app| app.shared_ingress_draft.take())
        {
            quick_note_draft.set(shared);
            share_ingress_active.set(true);
            quick_note_open.set(true);
        }
    });

    // Clear shell-local quick-note state whenever the paired hub changes or device unpairs so
    // personal drafts never cross hub boundaries.
    let active_hub_id = computed(move || {
        store.read(|app| (!app.is_unpaired()).then(|| app.session.store.hub_id.0.clone()))
    });
    let last_hub_id = signal(active_hub_id.get_untracked());
    effect(move || {
        let cur = active_hub_id.get();
        if last_hub_id.with_untracked(|prev| *prev != cur) {
            last_hub_id.set(cur);
            quick_note_draft.set(String::new());
            share_ingress_active.set(false);
            quick_note_open.set(false);
        }
    });

    // Sync `active_tab` if an inner view navigates to Project / MainChat / Waiting / Pairing / Seat.
    effect(move || {
        let route = store.read(|app| app.route.clone());
        match route {
            DesktopRoute::Project { .. } => {
                if active_tab.get_untracked() != MobileTab::Projects {
                    active_tab.set(MobileTab::Projects);
                }
            }
            DesktopRoute::MainChat => {
                if active_tab.get_untracked() != MobileTab::MainChat {
                    active_tab.set(MobileTab::MainChat);
                }
            }
            DesktopRoute::Waiting => {
                if active_tab.get_untracked() != MobileTab::Waiting {
                    active_tab.set(MobileTab::Waiting);
                }
            }
            DesktopRoute::Pairing => {
                if connect_sub.get_untracked() != ConnectSubTab::Pairing {
                    connect_sub.set(ConnectSubTab::Pairing);
                }
                if active_tab.get_untracked() != MobileTab::Connect {
                    active_tab.set(MobileTab::Connect);
                }
            }
            DesktopRoute::Seat => {
                if connect_sub.get_untracked() != ConnectSubTab::Seat {
                    connect_sub.set(ConnectSubTab::Seat);
                }
                if active_tab.get_untracked() != MobileTab::Connect {
                    active_tab.set(MobileTab::Connect);
                }
            }
            DesktopRoute::Settings(_) => {
                if connect_sub.get_untracked() != ConnectSubTab::Preferences {
                    connect_sub.set(ConnectSubTab::Preferences);
                }
                if active_tab.get_untracked() != MobileTab::Connect {
                    active_tab.set(MobileTab::Connect);
                }
            }
            DesktopRoute::Today
            | DesktopRoute::Knowledge
            | DesktopRoute::Board
            | DesktopRoute::FiveRings
            | DesktopRoute::Chart => {}
        }
    });

    // Android hardware / gesture back button handler.
    on_back_press(move || {
        if quick_note_open.get_untracked()
            || store.read_untracked(|app| app.shared_ingress_draft.is_some())
        {
            store.mutate(|app| app.dismiss_shared_ingress());
            quick_note_draft.set(String::new());
            share_ingress_active.set(false);
            quick_note_open.set(false);
            return true;
        }
        if store.dismiss_assist_popovers() {
            return true;
        }
        let (modal_open, insp_open, route) = store.read_untracked(|app| {
            (app.seat_modal_open, app.inspector.is_some(), app.route.clone())
        });
        if modal_open {
            store.close_seat_modal();
            return true;
        }
        if insp_open {
            store.close_inspector();
            return true;
        }
        match route {
            DesktopRoute::Project {
                mode: ProjectMode::Thread,
                ..
            } => {
                store.set_project_mode(ProjectMode::Dossier);
                true
            }
            DesktopRoute::Project {
                mode: ProjectMode::Dossier,
                ..
            } => {
                active_tab.set(MobileTab::Projects);
                store.open_today();
                true
            }
            _ => {
                if active_tab.get_untracked() != MobileTab::Today {
                    active_tab.set(MobileTab::Today);
                    store.open_today();
                    true
                } else {
                    false
                }
            }
        }
    });

    attach_probe_hooks();

    let route = computed(move || store.read(|app| app.route.clone()));
    let inspector_open = computed(move || store.read(|app| app.inspector.is_some()));
    let in_project_route = computed(move || matches!(route.get(), DesktopRoute::Project { .. }));
    let in_thread_route = computed(move || {
        matches!(
            route.get(),
            DesktopRoute::Project {
                mode: ProjectMode::Thread,
                ..
            }
        )
    });

    view()
        .test_id("mobile-shell")
        .relative()
        .flex_1()
        .bg(ui::surface_bg)
        .text_color(ui::fg)
        .on_layout(|_: &Bounds<Points>| note_first_layout())
        .child(mobile_top_bar(store, active_tab, quick_note_open))
        .child(
            view()
                .test_id("mobile-stage")
                .flex_1()
                .min_h(px(0.0))
                .bg(ui::surface_bg)
                .on_layout(move |b: &Bounds<Points>| {
                    if store.stage_width.get_untracked() != b.size.width.0 {
                        store.stage_width.set(b.size.width.0);
                    }
                })
                .child(when(
                    move || in_project_route.get(),
                    move || project_workbench_view(store),
                ))
                .child(when(
                    move || !in_project_route.get() && active_tab.get() == MobileTab::Today,
                    move || today_view(store),
                ))
                .child(when(
                    move || !in_project_route.get() && active_tab.get() == MobileTab::Waiting,
                    move || mobile_waiting_view(store, active_tab),
                ))
                .child(when(
                    move || !in_project_route.get() && active_tab.get() == MobileTab::Projects,
                    move || mobile_projects_view(store, active_tab),
                ))
                .child(when(
                    move || !in_project_route.get() && active_tab.get() == MobileTab::MainChat,
                    move || main_chat_view(store),
                ))
                .child(when(
                    move || !in_project_route.get() && active_tab.get() == MobileTab::Connect,
                    move || mobile_connect_view(store, connect_sub),
                )),
        )
        // Hide bottom bar while inside a full-screen Thread so keyboard & composer have full height.
        .child(when(
            move || !in_thread_route.get(),
            move || mobile_bottom_bar(store, active_tab),
        ))
        // Native swipe-to-dismiss `活页` bottom sheet (Outbox / Approval / Diff / Progress / HTML / Files).
        .child(bottom_sheet(
            "mobile-inspector-overlay",
            "活页",
            move || inspector_open.get(),
            move || store.close_inspector(),
            inspector_panel_mobile(store),
        ))
        // Native swipe-to-dismiss `3 秒随手记` / system share-ingress bottom sheet.
        .child(bottom_sheet(
            "mobile-quick-note-sheet",
            "3 秒随手记",
            move || quick_note_open.get(),
            move || {
                store.mutate(|app| app.dismiss_shared_ingress());
                quick_note_draft.set(String::new());
                share_ingress_active.set(false);
                quick_note_open.set(false);
            },
            mobile_quick_note_sheet(
                store,
                active_tab,
                quick_note_open,
                quick_note_draft,
                share_ingress_active,
            ),
        ))
        .child(when(
            move || store.read(|app| app.toast.is_some()),
            move || mobile_toast_overlay(store),
        ))
}

#[cfg(test)]
mod tests {
    use nsh_core::platform::Os;
    use nsh_engine::{EngineConfig, Environment, Points, Root, Size};
    use nsh_testing::Headless;

    use super::*;

    #[component]
    fn MobileTestApp() -> impl IntoElement {
        let mut state = ut_client::app_state::DesktopAppState::new_connected_demo();
        state.open_today();
        let store = AppStore::from_state(state);
        mobile_shell_with_store(store)
    }

    #[test]
    fn mobile_shell_navigates_tabs_projects_threads_and_fullscreen_inspector() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(390.0), Points(844.0)),
            ..EngineConfig::new(Root::of::<MobileTestApp>())
        })
        .expect("mobile headless start");

        // Starts on `今日` tab with bottom tab bar visible.
        app.wait_for("id:mobile-shell")?;
        app.wait_for("id:mobile-bottom-bar")?;
        app.wait_for("今日")?;

        // Switch to `项目` tab and verify demo project cards render.
        app.press("id:mobile-tab-projects")?;
        app.wait_for("id:mobile-projects-view")?;
        app.wait_for("id:mobile-project-card-proj-harbor-roster")?;

        // Drill into project dossier and verify back button + `+ 派活` action.
        app.press("id:mobile-project-open-proj-harbor-roster")?;
        app.wait_for("id:mobile-back-to-projects")?;
        app.wait_for("id:mobile-new-thread-btn")?;

        // Switching directly to `连接` tab from inside a project dossier exits the dossier cleanly.
        app.press("id:mobile-tab-connect")?;
        app.wait_for("id:mobile-connect-view")?;
        app.press("id:mobile-tab-projects")?;
        app.wait_for("id:mobile-projects-view")?;
        app.press("id:mobile-project-open-proj-harbor-roster")?;
        app.wait_for("id:mobile-back-to-projects")?;

        // Return to projects directory and drill directly into a thread.
        app.press("id:mobile-back-to-projects")?;
        app.wait_for("id:mobile-projects-view")?;
        app.press("id:mobile-thread-th_harbor_sched")?;
        app.wait_for("id:thread-workbench")?;
        app.wait_for("id:mobile-back-to-dossier")?;

        // Open full-screen `活页` sheet inside thread and close it with `← 返回`.
        app.press("id:mobile-thread-inspector-btn")?;
        app.wait_for("id:mobile-inspector-overlay")?;
        app.press("id:mobile-inspector-back-btn")?;
        assert!(!app.screen().matches("id:mobile-inspector-overlay")?);

        // Pop back to dossier, then projects, then switch to `主对话` and verify compact composer.
        app.press("id:mobile-back-to-dossier")?;
        app.wait_for("id:mobile-back-to-projects")?;
        app.press("id:mobile-tab-main-chat")?;
        app.wait_for("主对话")?;
        app.wait_for("id:composer-capsule")?;
        let capsule_h = app
            .screen()
            .layout("id:composer-capsule")?
            .expect("composer-capsule layout")
            .bounds
            .size
            .height
            .0;
        assert!(
            capsule_h <= 96.0,
            "mobile composer capsule should stay compact when empty (<=96pt), got {capsule_h}pt"
        );
        app.press("id:composer-options-toggle")?;
        app.wait_for("id:composer-options-tray")?;
        app.press("id:composer-options-toggle")?;
        assert!(!app.screen().matches("id:composer-options-tray")?);

        app.press("id:mobile-tab-connect")?;
        app.wait_for("id:mobile-connect-view")?;
        app.wait_for("id:mobile-connect-pairing")?;
        app.press("id:mobile-connect-seat")?;
        app.wait_for("席位与节点")?;

        Ok(())
    }

    #[component]
    fn MobileShareTestApp() -> impl IntoElement {
        let mut state = ut_client::app_state::DesktopAppState::new_connected_demo();
        state.open_today();
        state.ingest_shared_payload("Android 分享测试：排班规则链接 https://example.test/doc".into());
        let store = AppStore::from_state(state);
        mobile_shell_with_store(store)
    }

    #[test]
    fn mobile_s2_waiting_quick_note_and_fcm_toggle() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(390.0), Points(844.0)),
            ..EngineConfig::new(Root::of::<MobileTestApp>())
        })
        .expect("mobile s2 headless start");

        app.wait_for("id:mobile-shell")?;

        // 1. Dedicated `等你` tab with single-column cards + 3-tier snooze + full-screen inspector.
        app.press("id:mobile-tab-waiting")?;
        app.wait_for("id:mobile-waiting-view")?;
        app.wait_for("id:mobile-waiting-list")?;
        app.wait_for("id:waiting-snooze-row")?;
        app.press("id:mobile-waiting-open-approval-ap_send_vendor")?;
        app.wait_for("id:mobile-inspector-overlay")?;
        app.press("id:mobile-inspector-back-btn")?;
        assert!(!app.screen().matches("id:mobile-inspector-overlay")?);

        // 2. 3-second `+ 记` quick capture sheet.
        app.press("id:mobile-quick-note-btn")?;
        app.wait_for("id:mobile-quick-note-sheet")?;
        app.wait_for("3 秒随手记")?;
        app.type_text("id:mobile-quick-note-input", "路上想到：周五复盘留半小时")?;
        app.press("id:mobile-quick-note-save-btn")?;
        app.wait_for("已随手记下")?;
        assert!(!app.screen().matches("id:mobile-quick-note-sheet")?);

        // 3. Mobile FCM push toggle inside `连接 · 偏好`: starts OFF, toggling ON probes server.
        app.press("id:mobile-tab-connect")?;
        app.press("id:mobile-connect-prefs")?;
        app.wait_for("id:mobile-prefs-push-toggle")?;
        app.wait_for("默认关闭；开启后先探测主端 FCM 状态，私人内容仅提示「有一条私人的」")?;
        app.press("id:mobile-prefs-push-toggle")?;
        app.wait_for("主端未开启 FCM（将保持飞书与应用内「等你」提醒，不申请系统推送权限）")?;
        app.press("id:mobile-prefs-push-toggle")?;
        app.wait_for("默认关闭；开启后先探测主端 FCM 状态，私人内容仅提示「有一条私人的」")?;

        Ok(())
    }

    #[test]
    fn mobile_s2_action_send_share_ingress_routes_to_main_chat() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(390.0), Points(844.0)),
            ..EngineConfig::new(Root::of::<MobileShareTestApp>())
        })
        .expect("mobile share ingress start");

        app.wait_for("id:mobile-quick-note-sheet")?;
        app.wait_for("系统分享入站")?;
        // Fable P1-2 regression check: editing the ingested share payload must NOT be overwritten
        // by subsequent `rev` bumps or hub frames.
        app.type_text("id:mobile-quick-note-input", "（已核对）")?;
        app.press("id:mobile-share-to-main-btn")?;
        assert!(!app.screen().matches("id:mobile-quick-note-sheet")?);
        app.wait_for("主对话")?;
        app.wait_for("Android 分享测试：排班规则链接 https://example.test/doc（已核对）")?;

        Ok(())
    }

    #[component]
    fn Mobile360TestApp() -> impl IntoElement {
        let mut state = ut_client::app_state::DesktopAppState::new_connected_demo();
        state.open_today();
        state.today_briefing = None;
        state.notice = Some("配对成功（设备 dev_demo）".to_owned());
        if let Some(p) = state
            .session
            .store
            .projects
            .get_mut(&ProjectId("proj-harbor-roster".to_owned()))
            && let Some(first) = p.dirs.first_mut()
        {
            first.path =
                "/Users/example/workspace/very-long-repository-path-for-mobile-truncation-check"
                    .to_owned();
        }
        let store = AppStore::from_state(state);
        mobile_shell_with_store(store)
    }

    #[component]
    fn MobileUnpairedTestApp() -> impl IntoElement {
        let mut state = ut_client::app_state::DesktopAppState::new_connected_demo();
        state.is_demo_mode = false;
        state.unpair_current_hub();
        state.open_today();
        let store = AppStore::from_state(state);
        mobile_shell_with_store(store)
    }

    #[test]
    fn mobile_360pt_layout_fits_viewport_flips_theme_cleans_copy_and_dismisses_connect_notice()
    -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(360.0), Points(800.0)),
            environment: Environment {
                os: Os::Android,
                ..Environment::default()
            },
            ..EngineConfig::new(Root::of::<Mobile360TestApp>())
        })
        .expect("mobile 360pt headless start");

        app.wait_for("id:mobile-shell")?;
        app.wait_for("id:mobile-theme-toggle")?;

        // 1. Top bar theme toggle sits fully inside 360pt viewport and flips Sun/Moon label reactively.
        let toggle_bounds = app
            .screen()
            .layout("id:mobile-theme-toggle")?
            .expect("theme toggle layout")
            .bounds;
        let toggle_right = toggle_bounds.origin.x.0 + toggle_bounds.size.width.0;
        assert!(
            toggle_right <= 360.5,
            "mobile-theme-toggle overflows 360pt viewport: right={toggle_right}pt"
        );
        app.wait_for("label:切换夜间模式")?;
        app.press("id:mobile-theme-toggle")?;
        app.wait_for("label:切换日间模式")?;
        app.press("id:mobile-theme-toggle")?;
        app.wait_for("label:切换夜间模式")?;

        // 2. `今日` empty briefing button & project filter pills fit inside 360pt viewport.
        let gen_bounds = app
            .screen()
            .layout("id:briefing-generate-btn")?
            .expect("briefing-generate-btn layout")
            .bounds;
        assert!(
            gen_bounds.origin.x.0 + gen_bounds.size.width.0 <= 360.5,
            "briefing-generate-btn overflows 360pt viewport: {:?}",
            gen_bounds
        );
        let grouped_bounds = app
            .screen()
            .layout("id:board-tab-grouped")?
            .expect("board-tab-grouped layout")
            .bounds;
        assert!(
            grouped_bounds.origin.x.0 + grouped_bounds.size.width.0 <= 360.5,
            "board-tab-grouped overflows 360pt viewport: {:?}",
            grouped_bounds
        );

        // 3. Quick note sheet uses calm D26 copy without defensive privacy parentheticals.
        app.press("id:mobile-quick-note-btn")?;
        app.wait_for("id:mobile-quick-note-sheet")?;
        app.wait_for("记一句此刻的想法、体感或灵感。")?;
        assert!(!app.screen().matches("text:/仅本人可见|不进工作台|不落本机缓存盘/")?);
        app.press("id:mobile-quick-note-close-btn")?;

        // 4. Project dossier action buttons fit inside 360pt viewport.
        app.press("id:mobile-tab-projects")?;
        app.wait_for("id:mobile-project-open-proj-harbor-roster")?;
        app.press("id:mobile-project-open-proj-harbor-roster")?;
        app.wait_for("id:dossier-inspector-toggle")?;
        for btn_id in [
            "id:patrol-now-btn",
            "id:new-thread-btn",
            "id:dossier-inspector-toggle",
            "id:dossier-dir-0",
        ] {
            let b = app
                .screen()
                .layout(btn_id)?
                .unwrap_or_else(|| panic!("missing layout for {btn_id}"))
                .bounds;
            assert!(
                b.origin.x.0 + b.size.width.0 <= 360.5,
                "{btn_id} overflows 360pt viewport: {b:?}"
            );
        }

        // 5. `连接` tab keeps top bar inside 360pt, wraps seat rank controls inside card,
        // uses touch-friendly send-key copy, and dismisses stale pairing notice on tab leave.
        app.press("id:mobile-tab-connect")?;
        app.wait_for("id:mobile-connect-view")?;
        app.wait_for("id:pairing-notice")?;
        let connect_toggle = app
            .screen()
            .layout("id:mobile-theme-toggle")?
            .expect("connect theme toggle layout")
            .bounds;
        assert!(
            connect_toggle.origin.x.0 + connect_toggle.size.width.0 <= 360.5,
            "mobile-theme-toggle overflows on Connect tab: {connect_toggle:?}"
        );

        app.press("id:mobile-connect-seat")?;
        app.wait_for("id:node-seat-rank-node-vps-fallback")?;
        let rank_bounds = app
            .screen()
            .layout("id:node-seat-rank-node-vps-fallback")?
            .expect("node-seat-rank layout")
            .bounds;
        assert!(
            rank_bounds.origin.x.0 + rank_bounds.size.width.0 <= 360.5,
            "node-seat-rank overflows 360pt viewport: {rank_bounds:?}"
        );

        app.press("id:mobile-connect-prefs")?;
        app.wait_for("id:mobile-prefs-panel")?;
        app.wait_for("回车发送")?;
        app.wait_for("回车换行")?;
        assert!(!app.screen().matches("text:/⌘Enter/")?);

        // Leaving `连接` clears stale pairing notice so `主对话` renders clean.
        app.press("id:mobile-tab-main-chat")?;
        app.wait_for("主对话")?;
        assert!(!app.screen().matches("id:workspace-notice")?);

        Ok(())
    }

    #[test]
    fn mobile_url_scheme_deep_links_route_safely() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(360.0), Points(800.0)),
            environment: Environment {
                os: Os::Android,
                ..Environment::default()
            },
            ..EngineConfig::new(Root::of::<MobileTestApp>().url_schemes(["untread"]))
        })
        .expect("mobile deep link start");

        app.wait_for("id:mobile-shell")?;

        app.open_with_url("untread://waiting")?;
        app.wait_for("id:mobile-waiting-view")?;

        app.open_with_url("untread://main")?;
        app.wait_for("与飞书私聊同步 · 跨项目对话")?;

        app.open_with_url("untread://seat")?;
        app.wait_for("id:mobile-connect-view")?;
        app.wait_for("在线节点")?;

        app.open_with_url("untread://project/proj-harbor-roster")?;
        app.wait_for("id:mobile-back-to-projects")?;

        app.open_with_url("untread://item/personal")?;
        app.wait_for("id:today-scroll")?;

        // Pairing link pre-fills the input and opens `配对与钥匙串` for manual confirmation only.
        app.open_with_url(
            "untread://pair?hub=hub_test&relay=wss://relay.example.test&pub=abcd#fictional_secret",
        )?;
        app.wait_for("id:mobile-connect-view")?;
        app.wait_for("id:pair-link-input")?;
        app.wait_for("已填入配对链接，请核对后点击「生成设备密钥并配对」")?;

        Ok(())
    }

    #[test]
    fn mobile_unpaired_view_hides_stale_hub_endpoint() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(360.0), Points(800.0)),
            environment: Environment {
                os: Os::Android,
                ..Environment::default()
            },
            ..EngineConfig::new(Root::of::<MobileUnpairedTestApp>())
        })
        .expect("mobile unpaired start");

        app.wait_for("id:mobile-connect-view")?;
        app.wait_for("当前未配对主端，请粘贴配对链接完成连接")?;
        assert!(!app.screen().matches("text:/127\\.0\\.0\\.1/")?);

        Ok(())
    }
}
