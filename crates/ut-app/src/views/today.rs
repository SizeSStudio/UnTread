//! `今日` shows live decisions and project activity, not the morning snapshot.

use nsh_core::{platform::Os, prelude::*};
use ut_client::app_state::{
    ApprovalQueueGroup, DesktopAppState, InspectorState, ProjectMode, ProjectSignal,
    TodayProjectTab, UNGROUPED_PROJECT_LABEL, agent_spec_label, civil_from_days,
    event_distinct_summary, event_headline, event_kind_label, format_channel, format_clock,
    format_component_state, format_day_label, format_deadline_countdown, format_outbox_status,
    format_thread_status, local_day,
};
use ut_protocol::api::types::{LaneId, ProjectId};
use ut_protocol::api::views::{
    ComponentState, DreamFileDiffSummary, DreamRunView, EntityKind, LearnedItemView,
    LearnedStatusView, OutboxStatus, OutboxView, ProjectEventView, ProjectView, RunStatus,
    TaskStatus, ThreadRelation, ThreadStatus, ThreadView, WaitingKind, WaitingView,
    WaterLevelMode, WaterLevelView,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        MenuOption, accent_row, activity_strip, clickable_row, danger_button, disclosure,
        eyebrow_text, filter_pill, menu_select, more_actions, quiet_button,
        quiet_button_with_tooltip, section_heading, status_dot,
    },
};

const FOLIO_MAX_W: f32 = 840.0;

/// `12 月 13 日 · 周日` for a local day index.
fn cn_day_label(day: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["周四", "周五", "周六", "周日", "周一", "周二", "周三"];
    let (_, m, d) = civil_from_days(day);
    format!("{m} 月 {d} 日 · {}", WEEKDAYS[day.rem_euclid(7) as usize])
}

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

fn waiting_accent(w: &WaitingView) -> AdaptiveColor {
    match w.kind {
        WaitingKind::SeatAlert | WaitingKind::NeedsYou => ui::status_danger_color(),
        WaitingKind::MailDeadline if w.silent_consent => ui::status_danger_color(),
        WaitingKind::MailDeadline => ui::status_pending_color(),
        _ => ui::status_pending_color(),
    }
}

fn parse_mail_event_id(w: &WaitingView) -> Option<i64> {
    if w.kind != WaitingKind::MailDeadline {
        return None;
    }
    w.id.strip_prefix("event:")?.parse::<i64>().ok()
}

fn current_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn open_waiting_in_inspector(store: AppStore, w: &WaitingView) {
    let mobile = cfg!(target_os = "android") || os() == Os::Android;
    store.mutate(|app| {
        app.open_waiting_item(&w.id);
        if mobile && app.seat_modal_open {
            app.close_seat_modal();
            app.open_seat();
        }
    });
}

fn band(test_id: &str, head: impl IntoElement, body: impl IntoElement) -> impl IntoElement {
    view().test_id(test_id).gap_3().child(head).child(body)
}

fn band_head(
    title: &'static str,
    count: Option<Memo<usize>>,
    hint: impl IntoElement,
) -> impl IntoElement {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap_2()
        .pb_2()
        .border_b_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(section_heading(title))
                .child(when(
                    move || count.is_some(),
                    move || {
                        eyebrow_text(move || {
                            SharedString::from(count.map(|c| c.get()).unwrap_or(0).to_string())
                        })
                    },
                )),
        )
        .child(hint)
}

// ---------------------------------------------------------------- Hero header

fn hero(store: AppStore) -> impl IntoElement {
    let alerts = computed(move || {
        store.read(|app| {
            let mut labels = Vec::new();
            if let Some(status) = &app.session.store.hub_status {
                for c in &status.components {
                    if matches!(c.state, ComponentState::Degraded | ComponentState::Down) {
                        let name = match c.name.as_str() {
                            "feishu-user" => "飞书账号",
                            "feishu-bot" => "飞书机器人",
                            other => other,
                        };
                        let detail = c
                            .detail
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| format_component_state(c.state));
                        labels.push(format!("{name} · {detail}"));
                    }
                }
            }
            labels.join("\n")
        })
    });
    view()
        .gap_2()
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(
                    text("今日")
                        .test_id("route-title")
                        .text_2xl()
                        .font_weight(FontWeight::BOLD)
                        .text_color(ui::fg),
                )
                .child(
                    text(move || {
                        store.read(|app| SharedString::from(cn_day_label(app.timeline_today())))
                    })
                    .text_sm()
                    .text_color(ui::muted_fg),
                ),
        )
        .child(
            text(move || {
                store.read(|app| {
                    let active = app.running_and_review_threads();
                    let running = active
                        .iter()
                        .filter(|t| t.current_run.is_some() || t.status == ThreadStatus::Running)
                        .count();
                    let review = active.len() - running;
                    let mut parts = vec![format!("{} 个项目", app.session.store.projects.len())];
                    if running > 0 {
                        parts.push(format!("{running} 条运行中"));
                    }
                    if review > 0 {
                        parts.push(format!("{review} 条待复核"));
                    }
                    SharedString::from(parts.join(" · "))
                })
            })
            .test_id("today-summary")
            .text_sm()
            .tabular_nums()
            .text_color(ui::muted_fg),
        )
        .child(when(
            move || alerts.with(|a| !a.is_empty()),
            move || {
                text(move || SharedString::from(alerts.get()))
                    .test_id("today-lede-soft")
                    .text_sm()
                    .text_color(ui::status_pending_color)
            },
        ))
        .child(executive_pulse(store))
}

#[derive(Clone, PartialEq)]
struct DelegateInsightRow {
    lane: LaneId,
    title: String,
    origin: String,
    status_label: String,
    urgency: u8,
    agent: Option<String>,
    progress_line: Option<String>,
}

fn delegate_urgency(t: &ThreadView) -> Option<(u8, &'static str)> {
    if t.relation != Some(ThreadRelation::Delegate) || t.status == ThreadStatus::Archived {
        return None;
    }
    if t.delegate_status == Some(TaskStatus::Cancelled) {
        return None;
    }
    if t.delegate_status == Some(TaskStatus::Waiting) || t.status == ThreadStatus::Waiting {
        return Some((0, "等你决定"));
    }
    if t.delegate_status == Some(TaskStatus::Failed)
        || t.last_run_status == Some(RunStatus::Failed)
    {
        return Some((1, "执行失败"));
    }
    if t.status == ThreadStatus::Interrupted || t.last_run_status == Some(RunStatus::Interrupted) {
        return Some((2, "已中断"));
    }
    if t.current_run.is_some()
        || t.status == ThreadStatus::Running
        || t.delegate_status == Some(TaskStatus::Running)
    {
        return Some((3, "运行中"));
    }
    if t.status == ThreadStatus::Queued || t.delegate_status == Some(TaskStatus::Queued) {
        return Some((4, "排队中"));
    }
    if t.delegate_status == Some(TaskStatus::Done) || t.last_run_status == Some(RunStatus::Done) {
        return Some((5, "已完成"));
    }
    None
}

fn collect_delegate_insights(app: &DesktopAppState) -> Vec<DelegateInsightRow> {
    let mut rows: Vec<(u8, i64, DelegateInsightRow)> = Vec::new();
    for t in app.session.store.threads.values() {
        let Some((urgency, status_label)) = delegate_urgency(t) else {
            continue;
        };
        let title = t
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&t.id.0)
            .to_owned();
        let origin = t
            .project_id
            .as_ref()
            .and_then(|pid| app.session.store.projects.get(pid))
            .map(|p| format!("来自 {}", p.name))
            .or_else(|| {
                t.parent_lane.as_ref().map(|pl| {
                    if pl.0 == ut_protocol::api::policy::MAIN_LANE_ID {
                        "来自 主对话".to_owned()
                    } else {
                        app.session
                            .store
                            .threads
                            .get(pl)
                            .and_then(|pt| pt.title.as_deref())
                            .map(|n| format!("来自 {n}"))
                            .unwrap_or_else(|| "委派子任务".to_owned())
                    }
                })
            })
            .unwrap_or_else(|| "委派子任务".to_owned());
        let agent = t
            .current_run
            .as_ref()
            .and_then(|rid| app.session.store.runs.get(rid))
            .map(|r| agent_spec_label(Some(&r.agent)))
            .or_else(|| t.delegate_agent.as_ref().map(|a| agent_spec_label(Some(a))));
        let progress_line = app
            .session
            .store
            .progress_by_lane
            .get(&t.id)
            .and_then(|p| {
                [&p.done, &p.next, &p.goal]
                    .into_iter()
                    .map(|s| s.trim())
                    .find(|s| !s.is_empty())
                    .map(str::to_owned)
            });
        let recency = t.last_item_at.unwrap_or(t.created_at);
        rows.push((
            urgency,
            recency,
            DelegateInsightRow {
                lane: t.id.clone(),
                title,
                origin,
                status_label: status_label.to_owned(),
                urgency,
                agent,
                progress_line,
            },
        ));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    rows.truncate(6);
    rows.into_iter().map(|(_, _, row)| row).collect()
}

fn pulse_tile(
    test_id: &str,
    eyebrow: &'static str,
    dot_color: impl Fn() -> AdaptiveColor + 'static,
    headline: impl IntoReactive<SharedString>,
    detail: impl IntoReactive<SharedString>,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    view()
        .flex_1()
        .min_w(px(176.0))
        .child(clickable_row(
            test_id,
            || false,
            on_press,
            view()
                .w_full()
                .px_3()
                .py_2p5()
                .gap_1()
                .rounded(px(10.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(status_dot(dot_color))
                        .child(eyebrow_text(eyebrow)),
                )
                .child(
                    text(headline)
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .number_of_lines(1)
                        .text_color(ui::fg),
                )
                .child(
                    text(detail)
                        .text_xs()
                        .number_of_lines(1)
                        .text_color(ui::muted_fg),
                ),
        ))
}

#[derive(Clone, PartialEq)]
struct ExecutivePulse {
    blocker_count: usize,
    top_blocker_hint: String,
    top_blocker_lane: Option<LaneId>,
    top_blocker_waiting: Option<WaitingView>,
    running_count: usize,
    momentum_headline: String,
    momentum_detail: String,
    top_running_lane: Option<LaneId>,
    deadline_headline: String,
    deadline_detail: String,
    deadline_urgent: bool,
    nearest_deadline: Option<WaitingView>,
    danger_projects: usize,
    attention_projects: usize,
    proj_headline: String,
    proj_detail: String,
    top_attention_proj: Option<ProjectId>,
}

/// Wave E: High-insight bigger-picture cockpit pulse at the top of `今日`.
fn executive_pulse(store: AppStore) -> impl IntoElement {
    let pulse = computed(move || {
        store.read(|app| {
            let now = current_epoch_ms();
            let waiting: Vec<WaitingView> = app
                .session
                .store
                .waiting_sorted()
                .into_iter()
                .cloned()
                .collect();
            let delegates = collect_delegate_insights(app);
            let blocked_delegates: Vec<&DelegateInsightRow> =
                delegates.iter().filter(|d| d.urgency <= 2).collect();
            let running_delegates = delegates.iter().filter(|d| d.urgency == 3).count();

            let blocker_count = waiting.len() + blocked_delegates.len();
            let top_blocker_hint = if let Some(d) = blocked_delegates.first() {
                format!("子任务「{}」{}", d.title, d.status_label)
            } else if let Some(w) = waiting.first() {
                w.title.clone()
            } else {
                "当前无卡点，可放心推进主线".to_owned()
            };
            let top_blocker_lane = blocked_delegates.first().map(|d| d.lane.clone());
            let top_blocker_waiting = waiting.first().cloned();

            let running_threads: Vec<&ThreadView> = app
                .session
                .store
                .threads
                .values()
                .filter(|t| {
                    t.status != ThreadStatus::Archived
                        && (t.current_run.is_some() || t.status == ThreadStatus::Running)
                })
                .collect();
            let total_queued: u32 = app
                .session
                .store
                .threads
                .values()
                .filter(|t| t.status != ThreadStatus::Archived)
                .map(|t| t.queued_inputs)
                .sum();
            let momentum_headline = if running_threads.is_empty() {
                if total_queued > 0 {
                    format!("{total_queued} 条待发排队")
                } else {
                    "当前安静".to_owned()
                }
            } else {
                format!("{} 条推进中", running_threads.len())
            };
            let momentum_detail = if running_delegates > 0 {
                format!("含 {running_delegates} 条委派 · {total_queued} 条排队")
            } else if let Some(first) = running_threads.first() {
                first
                    .title
                    .clone()
                    .unwrap_or_else(|| "主对话运行中".to_owned())
            } else {
                "点此回到主对话发起新任务".to_owned()
            };
            let top_running_lane = running_threads.first().map(|t| t.id.clone());

            let nearest_deadline = waiting
                .iter()
                .filter(|w| w.kind == WaitingKind::MailDeadline)
                .min_by_key(|w| (!w.silent_consent, w.due_at.unwrap_or(i64::MAX)))
                .cloned();
            let (deadline_headline, deadline_detail, deadline_urgent) = match &nearest_deadline {
                Some(w) => {
                    let head = match w.due_at {
                        Some(due) => format_deadline_countdown(due, now, w.silent_consent),
                        None if w.silent_consent => "超期视为无异议".to_owned(),
                        None => "有待办截止".to_owned(),
                    };
                    (
                        head,
                        w.title.clone(),
                        w.silent_consent || w.due_at.is_some_and(|d| d <= now + 86_400_000),
                    )
                }
                None => (
                    "无紧迫截止".to_owned(),
                    "近期邮件与审批均无到期风险".to_owned(),
                    false,
                ),
            };

            let mut danger_projects = 0usize;
            let mut attention_projects = 0usize;
            let mut live_projects = 0usize;
            let mut top_attention_proj: Option<(ProjectId, String)> = None;
            for p in app.session.store.projects.values() {
                match app.project_signal(p) {
                    ProjectSignal::Danger => {
                        danger_projects += 1;
                        if top_attention_proj.is_none() {
                            top_attention_proj = Some((p.id.clone(), p.name.clone()));
                        }
                    }
                    ProjectSignal::Attention => {
                        attention_projects += 1;
                        if top_attention_proj.is_none() {
                            top_attention_proj = Some((p.id.clone(), p.name.clone()));
                        }
                    }
                    ProjectSignal::Running => live_projects += 1,
                    ProjectSignal::Idle => {}
                }
            }
            let total_projects = app.session.store.projects.len();
            let proj_headline = if danger_projects > 0 {
                format!("{danger_projects} 有风险 · {live_projects} 推进中")
            } else if attention_projects > 0 {
                format!("{attention_projects} 需关注 · {live_projects} 推进中")
            } else if live_projects > 0 {
                format!("{live_projects} 个项目推进中")
            } else {
                format!("{total_projects} 个项目平稳")
            };
            let proj_detail = top_attention_proj
                .as_ref()
                .map(|(_, name)| format!("优先看：{name}"))
                .unwrap_or_else(|| "各项目暂无未决风险".to_owned());

            ExecutivePulse {
                blocker_count,
                top_blocker_hint,
                top_blocker_lane,
                top_blocker_waiting,
                running_count: running_threads.len(),
                momentum_headline,
                momentum_detail,
                top_running_lane,
                deadline_headline,
                deadline_detail,
                deadline_urgent,
                nearest_deadline,
                danger_projects,
                attention_projects,
                proj_headline,
                proj_detail,
                top_attention_proj: top_attention_proj.map(|(id, _)| id),
            }
        })
    });

    view()
        .test_id("today-executive-pulse")
        .pt_2()
        .flex_row()
        .flex_wrap()
        .gap_2()
        .child(pulse_tile(
            "today-pulse-blockers",
            "阻塞与待决",
            move || {
                if pulse.with(|p| p.blocker_count > 0) {
                    ui::status_danger_color()
                } else {
                    ui::status_online_color()
                }
            },
            move || {
                pulse.with(|p| {
                    SharedString::from(if p.blocker_count == 0 {
                        "零阻塞".to_owned()
                    } else {
                        format!("{} 项待介入", p.blocker_count)
                    })
                })
            },
            move || pulse.with(|p| SharedString::from(p.top_blocker_hint.clone())),
            move || {
                let (lane, wait) = pulse.with_untracked(|p| {
                    (p.top_blocker_lane.clone(), p.top_blocker_waiting.clone())
                });
                if let Some(l) = lane {
                    store.select_thread(l);
                } else if let Some(w) = wait {
                    open_waiting_in_inspector(store, &w);
                } else {
                    store.open_waiting();
                }
            },
        ))
        .child(pulse_tile(
            "today-pulse-momentum",
            "推进势能",
            move || {
                if pulse.with(|p| p.running_count > 0) {
                    ui::status_online_color()
                } else {
                    ui::muted_fg()
                }
            },
            move || pulse.with(|p| SharedString::from(p.momentum_headline.clone())),
            move || pulse.with(|p| SharedString::from(p.momentum_detail.clone())),
            move || {
                let lane = pulse.with_untracked(|p| p.top_running_lane.clone());
                if let Some(l) = lane {
                    store.select_thread(l);
                } else {
                    store.open_main_chat();
                }
            },
        ))
        .child(pulse_tile(
            "today-pulse-deadlines",
            "截止提醒",
            move || {
                if pulse.with(|p| p.deadline_urgent) {
                    ui::status_pending_color()
                } else {
                    ui::muted_fg()
                }
            },
            move || pulse.with(|p| SharedString::from(p.deadline_headline.clone())),
            move || pulse.with(|p| SharedString::from(p.deadline_detail.clone())),
            move || {
                if let Some(w) = pulse.with_untracked(|p| p.nearest_deadline.clone()) {
                    open_waiting_in_inspector(store, &w);
                }
            },
        ))
        .child(pulse_tile(
            "today-pulse-projects",
            "项目健康",
            move || {
                pulse.with(|p| {
                    if p.danger_projects > 0 {
                        ui::status_danger_color()
                    } else if p.attention_projects > 0 {
                        ui::status_pending_color()
                    } else {
                        ui::status_online_color()
                    }
                })
            },
            move || pulse.with(|p| SharedString::from(p.proj_headline.clone())),
            move || pulse.with(|p| SharedString::from(p.proj_detail.clone())),
            move || {
                let (has_alert, pid) = pulse.with_untracked(|p| {
                    (
                        p.danger_projects + p.attention_projects > 0,
                        p.top_attention_proj.clone(),
                    )
                });
                if has_alert {
                    store.set_today_board_tab(TodayProjectTab::Attention);
                } else if let Some(id) = pid {
                    store.open_project(id, ProjectMode::Dossier);
                }
            },
        ))
}

/// Wave E: Live steward & delegated child worker progress band with 1-click split-view drill-down.
fn delegates_band(store: AppStore) -> impl IntoElement {
    let rows = computed(move || store.read(collect_delegate_insights));
    let count = computed(move || rows.with(Vec::len));
    when(
        move || count.get() > 0,
        move || {
            let head = band_head(
                "委派进展",
                Some(count),
                quiet_button(
                    "today-delegates-main-btn",
                    "去主对话 →",
                    || false,
                    || false,
                    move || store.open_main_chat(),
                ),
            );
            let body = view().child(each(
                rows,
                |r: &DelegateInsightRow| r.lane.0.clone(),
                move |row_sig, _| {
                    let init = row_sig.get_untracked();
                    let clean = sanitize_id(&init.lane.0);
                    let lane_open = init.lane.clone();
                    let lane_split = init.lane;
                    view()
                        .test_id(&format!("today-delegate-{clean}"))
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .py_2p5()
                        .px_2()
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
                                        .gap_2()
                                        .child(status_dot(move || {
                                            row_sig.with(|r| match r.urgency {
                                                0 => ui::status_pending_color(),
                                                1 | 2 => ui::status_danger_color(),
                                                3 => ui::status_online_color(),
                                                _ => ui::muted_fg(),
                                            })
                                        }))
                                        .child(
                                            text(move || {
                                                row_sig.with(|r| SharedString::from(r.title.clone()))
                                            })
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .number_of_lines(1)
                                            .text_color(ui::fg),
                                        )
                                        .child(eyebrow_text(move || {
                                            row_sig.with(|r| {
                                                let mut meta =
                                                    vec![r.status_label.clone(), r.origin.clone()];
                                                if let Some(a) = &r.agent {
                                                    meta.push(a.clone());
                                                }
                                                SharedString::from(meta.join(" · "))
                                            })
                                        })),
                                )
                                .child(when(
                                    move || row_sig.with(|r| r.progress_line.is_some()),
                                    move || {
                                        text(move || {
                                            row_sig.with(|r| {
                                                SharedString::from(
                                                    r.progress_line.clone().unwrap_or_default(),
                                                )
                                            })
                                        })
                                        .text_xs()
                                        .number_of_lines(1)
                                        .text_color(ui::muted_fg)
                                    },
                                )),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .flex_shrink_0()
                                .child(quiet_button(
                                    &format!("today-delegate-split-{clean}"),
                                    "分屏",
                                    || false,
                                    || false,
                                    move || store.open_in_secondary_pane(lane_split.clone()),
                                ))
                                .child(quiet_button(
                                    &format!("today-delegate-open-{clean}"),
                                    "进入 →",
                                    || false,
                                    || false,
                                    move || store.select_thread(lane_open.clone()),
                                )),
                        )
                },
            ));
            band("today-band-delegates", head, body)
        },
    )
}

fn waiting_detail(app: &DesktopAppState, w: &WaitingView) -> String {
    let outbox = app
        .waiting_outbox_id(w)
        .and_then(|id| app.session.store.outbox.get(&id));
    let mut parts = vec![app.waiting_label(w).to_owned()];
    if let Some(due) = w.due_at {
        parts.push(format_deadline_countdown(
            due,
            current_epoch_ms(),
            w.silent_consent,
        ));
    } else if w.silent_consent {
        parts.push("超期视为无异议".to_owned());
    }
    if let Some(project) = w
        .project_id
        .as_ref()
        .and_then(|id| app.session.store.projects.get(id))
    {
        parts.push(project.name.clone());
    }
    if let Some(detail) = w.detail.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(detail.to_owned());
    }
    if let Some(ob) = outbox {
        let channel = format_channel(ob.channel);
        if w.title.contains(&ob.target.display) {
            parts.push(channel.to_owned());
        } else {
            parts.push(format!("{channel} → {}", ob.target.display));
        }
        if ob.draft_version > 1 {
            parts.push(format!("v{}", ob.draft_version));
        }
    }
    parts.join(" · ")
}

fn waiting_row(store: AppStore, w_sig: ReadSignal<WaitingView>) -> impl IntoElement {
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
            if let Some(ob_id) = app.waiting_outbox_id(&w) {
                return matches!(insp, InspectorState::Outbox(id) if id == &ob_id);
            }
            matches!(
                (w.target.entity, insp),
                (EntityKind::Approval, InspectorState::Approval(aid)) if aid.0 == w.target.id
            )
        })
    });

    view()
        .test_id(&row_tid)
        .flex_row()
        .items_center()
        .flex_wrap()
        .border_b_1()
        .border_color(ui::border_color)
        .child(
            view().flex_1().min_w(px(0.0)).child(clickable_row(
                &btn_tid,
                move || is_selected.get(),
                move || open_waiting_in_inspector(store, &w_sig.get_untracked()),
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_3()
                    .child(status_dot(move || w_sig.with(waiting_accent)))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap_1()
                            .child(
                                text(move || w_sig.with(|w| SharedString::from(w.title.clone())))
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .number_of_lines(2)
                                    .text_color(ui::fg),
                            )
                            .child(
                                text(move || {
                                    w_sig.with(|w| {
                                        store.read(|app| SharedString::from(waiting_detail(app, w)))
                                    })
                                })
                                .text_xs()
                                .number_of_lines(2)
                                .text_color(ui::muted_fg),
                            ),
                    )
                    .child(
                        text(move || {
                            w_sig.with(|w| match w.kind {
                                WaitingKind::MailDeadline if w.lane.is_some() => "看预研",
                                WaitingKind::Ask => "回复",
                                WaitingKind::OutboxConfirm => "核对",
                                WaitingKind::ReviewVerdict => "复核",
                                _ if w.target.entity == EntityKind::Outbox => "核对",
                                _ => "查看",
                            })
                        })
                        .text_xs()
                        .text_color(ui::fg),
                    ),
            )),
        )
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(when(
                    move || {
                        w_sig.with(|w| {
                            w.kind == WaitingKind::MailDeadline
                                && w.project_id.is_none()
                                && w.suggested_project
                                    .as_deref()
                                    .is_some_and(|s| !s.trim().is_empty())
                        })
                    },
                    {
                        let clean = clean.clone();
                        move || {
                            quiet_button(
                                &format!("today-mail-promote-{clean}"),
                                "建项目",
                                || false,
                                move || store.read(|app| app.is_unpaired()),
                                move || {
                                    let w = w_sig.get_untracked();
                                    if let (Some(eid), Some(name)) =
                                        (parse_mail_event_id(&w), w.suggested_project.clone())
                                    {
                                        store.promote_event_project(eid, name, None);
                                    }
                                },
                            )
                        }
                    },
                ))
                .child(when(
                    move || w_sig.with(|w| parse_mail_event_id(w).is_some()),
                    {
                        let clean = clean.clone();
                        move || {
                            quiet_button(
                                &format!("today-mail-done-{clean}"),
                                "已处理",
                                || false,
                                move || store.read(|app| app.is_unpaired()),
                                move || {
                                    let w = w_sig.get_untracked();
                                    if let Some(eid) = parse_mail_event_id(&w) {
                                        store.resolve_mail_event(eid, "done");
                                    }
                                },
                            )
                        }
                    },
                ))
                .child(when(
                    move || {
                        let w = w_sig.get();
                        store.read(|app| {
                            app.waiting_outbox_id(&w)
                                .is_some_and(|ob_id| app.can_discard_outbox(&ob_id))
                        })
                    },
                    {
                        let clean = clean.clone();
                        move || {
                            more_actions(
                                &format!("today-more-{clean}"),
                                danger_button(
                                    &format!("today-discard-outbox-{clean}"),
                                    "删除待发",
                                    move || {
                                        let w = w_sig.get();
                                        store.read(|app| {
                                            app.waiting_outbox_id(&w)
                                                .is_none_or(|ob_id| !app.can_discard_outbox(&ob_id))
                                        })
                                    },
                                    move || {
                                        let w = w_sig.get_untracked();
                                        if let Some(ob_id) =
                                            store.read_untracked(|app| app.waiting_outbox_id(&w))
                                        {
                                            store.discard_outbox(ob_id);
                                        }
                                    },
                                ),
                            )
                        }
                    },
                )),
        )
}

fn group_header(group: ReadSignal<ApprovalQueueGroup>) -> impl IntoElement {
    view()
        .test_id(group.get_untracked().id)
        .flex_row()
        .items_center()
        .justify_between()
        .px_1()
        .pt_2()
        .pb_1()
        .child(
            text(move || group.with(|g| SharedString::from(g.title)))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::muted_fg),
        )
        .child(eyebrow_text(move || {
            group.with(|g| SharedString::from(g.count.to_string()))
        }))
}

fn decision_band(store: AppStore) -> impl IntoElement {
    let show_done = signal(false);
    let waiting_items = computed(move || store.read(DesktopAppState::today_waiting));
    let groups = computed(move || store.read(|app| app.approval_queue_groups()));
    let group = move |id: &'static str| {
        computed(move || groups.with(|gs| gs.iter().find(|g| g.id == id).cloned()))
    };
    let needs_you = group("needs-you");
    let running_group = group("running");
    let done_group = group("done");
    let running = computed(move || {
        store.read(|app| {
            app.running_and_review_threads()
                .into_iter()
                .filter(|t| t.current_run.is_some() || t.status == ThreadStatus::Running)
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let done = computed(move || {
        store.read(|app| {
            let mut list: Vec<OutboxView> = app
                .session
                .store
                .outbox
                .values()
                .filter(|o| matches!(o.status, OutboxStatus::Sent | OutboxStatus::Rejected))
                .cloned()
                .collect();
            list.sort_by_key(|o| std::cmp::Reverse(o.updated_at));
            list
        })
    });
    let head = band_head(
        "待你定夺",
        Some(computed(move || waiting_items.with(Vec::len))),
        quiet_button(
            "nav-waiting",
            "按分类查看",
            || false,
            || false,
            move || store.open_waiting(),
        ),
    );

    let body = view()
        .test_id("approval-queue-groups")
        .gap_1()
        .child(when(
            move || needs_you.get().is_none(),
            || {
                text("待办已清空")
                    .test_id("today-decisions-empty")
                    .text_sm()
                    .text_color(ui::muted_fg)
            },
        ))
        .child(view().test_id("needs-you").child(each(
            waiting_items,
            |w: &WaitingView| w.id.clone(),
            move |w, _| waiting_row(store, w),
        )))
        // Group 2 · 正在运行
        .child(each(
            computed(move || running_group.get().into_iter().collect::<Vec<_>>()),
            |g: &ApprovalQueueGroup| g.id,
            move |g, _| {
                view().child(group_header(g)).child(each(
                    running,
                    |t: &ThreadView| t.id.0.clone(),
                    move |t, _| {
                        let lane = t.get_untracked().id;
                        let tid = format!("today-running-{}", sanitize_id(&lane.0));
                        clickable_row(
                            &tid,
                            || false,
                            move || store.select_thread(lane.clone()),
                            view()
                                .w_full()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .py_2()
                                .child(status_dot(ui::status_online_color))
                                .child(
                                    text(move || {
                                        t.with(|t| {
                                            SharedString::from(format!(
                                                "{} · {}",
                                                t.title.clone().unwrap_or_else(|| t.id.0.clone()),
                                                format_thread_status(t.status)
                                            ))
                                        })
                                    })
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_xs()
                                    .number_of_lines(1)
                                    .text_color(ui::fg),
                                ),
                        )
                    },
                ))
            },
        ))
        // Group 3 · 已完成 (folded by default: calm)
        .child(each(
            computed(move || done_group.get().into_iter().collect::<Vec<_>>()),
            |g: &ApprovalQueueGroup| g.id,
            move |g, _| {
                disclosure(
                    move || show_done.get(),
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(group_header(g))
                        .child(quiet_button(
                            "today-done-toggle",
                            move || {
                                SharedString::from(if show_done.get() {
                                    "收起"
                                } else {
                                    "展开"
                                })
                            },
                            move || show_done.get(),
                            || false,
                            move || show_done.update(|v| *v = !*v),
                        )),
                    view().child(each(
                        done,
                        |o: &OutboxView| o.id.0.clone(),
                        move |ob, _| {
                            let id = ob.get_untracked().id;
                            let tid = format!("today-done-{}", sanitize_id(&id.0));
                            clickable_row(
                                &tid,
                                || false,
                                move || store.open_outbox_inspector(id.clone()),
                                view().w_full().min_w(px(0.0)).px_3().py_2().child(
                                    text(move || {
                                        ob.with(|o| {
                                            SharedString::from(format!(
                                                "{} · {} → {}",
                                                format_outbox_status(o.status),
                                                format_channel(o.channel),
                                                o.target.display
                                            ))
                                        })
                                    })
                                    .w_full()
                                    .min_w(px(0.0))
                                    .text_xs()
                                    .number_of_lines(1)
                                    .text_color(ui::muted_fg),
                                ),
                            )
                        },
                    )),
                )
            },
        ));

    band("today-band-decisions", head, body)
}

fn daily_controls(store: AppStore) -> impl IntoElement {
    let has_context = computed(move || {
        store.read(|app| {
            pending_dream_diff(app).is_some()
                || app.today_briefing.as_ref().is_some_and(|b| {
                    b.learned_recent
                        .iter()
                        .any(|item| item.status == LearnedStatusView::Active)
                })
        })
    });
    view().gap_2().child(water_level_strip(store)).child(when(
        move || has_context.get(),
        move || {
            ui::controls::disclosure_row(
                "today-memory-toggle",
                "近期记忆变化",
                view()
                    .pt_2()
                    .gap_2()
                    .child(dream_diff_card(store))
                    .child(learned_strip(store)),
            )
        },
    ))
}

/// Water level as the hub last reported it: the soul status if loaded, else the briefing's copy.
fn current_water_level(app: &DesktopAppState) -> Option<WaterLevelView> {
    app.soul_status
        .as_ref()
        .map(|s| s.water_level.clone())
        .or_else(|| {
            app.today_briefing
                .as_ref()
                .and_then(|b| b.water_level.clone())
        })
}

/// Last night's `dream` diff, unless it has been rolled back (by any copy the client holds).
fn pending_dream_diff(app: &DesktopAppState) -> Option<DreamRunView> {
    let run = app
        .today_briefing
        .as_ref()
        .and_then(|b| b.dream_diff.clone())
        .or_else(|| {
            app.soul_status
                .as_ref()
                .and_then(|s| s.latest_dream.clone())
        })?;
    let rolled_back = run.rolled_back_at.is_some()
        || app
            .dream_history
            .iter()
            .any(|r| r.run_id == run.run_id && r.rolled_back_at.is_some());
    (!rolled_back).then_some(run)
}

fn soft_pill(test_id: &str, label: impl IntoReactive<SharedString>) -> impl IntoElement {
    view()
        .test_id(test_id)
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(ui::muted_bg)
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .tabular_nums()
                .text_color(ui::muted_fg),
        )
}

/// `省心中 · 第 N 天` / `夜里暂存 N 条` pills and the quiet `切至省心` ⇄ `恢复常态` switch.
fn water_level_strip(store: AppStore) -> impl IntoElement {
    let level = computed(move || store.read(current_water_level));
    let is_rest =
        move || level.with(|l| l.as_ref().is_some_and(|l| l.mode == WaterLevelMode::Rest));
    let buffered = computed(move || {
        store.read(|app| {
            app.today_briefing
                .as_ref()
                .map_or(0, |b| b.buffered_night_count)
        })
    });
    when(
        move || level.with(Option::is_some) || buffered.get() > 0,
        move || {
            view()
                .test_id("today-soul-strip")
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(when(is_rest, move || {
                    soft_pill("today-water-level-badge", move || {
                        level.with(|l| {
                            SharedString::from(format!(
                                "省心中 · 第 {} 天",
                                l.as_ref().map_or(1, |l| l.days_in_rest.max(1))
                            ))
                        })
                    })
                }))
                .child(when(
                    move || buffered.get() > 0,
                    move || {
                        soft_pill("today-buffered-night-badge", move || {
                            SharedString::from(format!("夜里暂存 {} 条", buffered.get()))
                        })
                    },
                ))
                .child(view().flex_1())
                .child(when(
                    move || level.with(Option::is_some),
                    move || {
                        quiet_button_with_tooltip(
                            "today-water-level-toggle",
                            move || {
                                SharedString::from(if is_rest() {
                                    "恢复常态"
                                } else {
                                    "切至省心"
                                })
                            },
                            move || {
                                SharedString::from(if is_rest() {
                                    "恢复平常的推送节奏"
                                } else {
                                    "仅保留待回复与告警，非紧急推迟至次日晨报"
                                })
                            },
                            || false,
                            move || store.read(DesktopAppState::is_unpaired),
                            move || store.set_water_level(!is_rest()),
                        )
                    },
                ))
        },
    )
}

fn dream_file_row(
    file: ReadSignal<DreamFileDiffSummary>,
    expanded: Signal<bool>,
) -> impl IntoElement {
    view()
        .gap_1()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    text(move || file.with(|f| SharedString::from(f.path.clone())))
                        .flex_1()
                        .min_w(px(0.0))
                        .number_of_lines(1)
                        .text_sm()
                        .text_color(ui::fg),
                )
                .child(eyebrow_text(move || {
                    file.with(|f| {
                        SharedString::from(format!("+{} / -{}", f.added_count, f.removed_count))
                    })
                })),
        )
        .child(when(
            move || expanded.get(),
            move || {
                text(move || {
                    file.with(|f| {
                        let lines: Vec<String> = f
                            .added_lines
                            .iter()
                            .map(|l| format!("+ {l}"))
                            .chain(f.removed_lines.iter().map(|l| format!("- {l}")))
                            .collect();
                        SharedString::from(lines.join("\n"))
                    })
                })
                .text_xs()
                .line_height(px(18.0))
                .text_color(ui::muted_fg)
            },
        ))
}

/// `昨晚记忆变动`: what the nightly `dream` changed, with a one-click rollback (DESIGN §读1.3).
fn dream_diff_card(store: AppStore) -> impl IntoElement {
    let run = computed(move || store.read(pending_dream_diff));
    when(
        move || run.with(Option::is_some),
        move || {
            let expanded = signal(false);
            let files = computed(move || {
                run.with(|r| r.as_ref().map(|r| r.files.clone()).unwrap_or_default())
            });
            let has_lines = move || {
                files.with(|fs| {
                    fs.iter()
                        .any(|f| !f.added_lines.is_empty() || !f.removed_lines.is_empty())
                })
            };
            view()
                .test_id("today-dream-diff")
                .mt_2()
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
                        .gap_2()
                        .child(eyebrow_text("昨晚记忆变动"))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(when(has_lines, move || {
                                    quiet_button(
                                        "today-dream-expand-btn",
                                        move || {
                                            SharedString::from(if expanded.get() {
                                                "收起明细"
                                            } else {
                                                "看明细"
                                            })
                                        },
                                        move || expanded.get(),
                                        || false,
                                        move || expanded.update(|v| *v = !*v),
                                    )
                                }))
                                .child(quiet_button(
                                    "today-dream-rollback-btn",
                                    "撤销昨晚改动",
                                    || false,
                                    move || store.read(DesktopAppState::is_unpaired),
                                    move || {
                                        if let Some(id) = run.with_untracked(|r| {
                                            r.as_ref().map(|r| r.run_id.clone())
                                        }) {
                                            store.rollback_dream_run(id);
                                        }
                                    },
                                )),
                        ),
                )
                .child(
                    text(move || {
                        run.with(|r| {
                            SharedString::from(
                                r.as_ref()
                                    .map(|r| r.summary_line.clone())
                                    .unwrap_or_default(),
                            )
                        })
                    })
                    .test_id("today-dream-summary")
                    .text_sm()
                    .text_color(ui::fg),
                )
                .child(view().gap_1p5().child(each(
                    files,
                    |f: &DreamFileDiffSummary| f.path.clone(),
                    move |file, _| dream_file_row(file, expanded),
                )))
        },
    )
}

/// `最近学到的`: active style notes from the briefing, each with a quiet inline `否决`.
fn learned_strip(store: AppStore) -> impl IntoElement {
    let items = computed(move || {
        store.read(|app| {
            app.today_briefing
                .as_ref()
                .map(|b| {
                    b.learned_recent
                        .iter()
                        .filter(|i| i.status == LearnedStatusView::Active)
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    when(
        move || items.with(|l| !l.is_empty()),
        move || {
            view()
                .test_id("today-learned-strip")
                .mt_2()
                .gap_1()
                .child(eyebrow_text("最近学到的"))
                .child(each(
                    items,
                    |i: &LearnedItemView| i.id.clone(),
                    move |item, _| {
                        // Rows are keyed by id, which never changes for the row.
                        let id = item.with_untracked(|i| i.id.clone());
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                text(move || item.with(|i| SharedString::from(i.summary.clone())))
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .number_of_lines(2)
                                    .text_sm()
                                    .text_color(ui::fg),
                            )
                            .child(quiet_button(
                                &format!("today-learned-veto-{}", sanitize_id(&id)),
                                "否决",
                                || false,
                                move || store.read(DesktopAppState::is_unpaired),
                                move || store.veto_learned_item(id.clone(), None),
                            ))
                    },
                ))
        },
    )
}

// ---------------------------------------------------------------- 项目

/// Only projects with something to say get a dot: red failure, amber waiting on me, green running.
fn project_dot(app: &DesktopAppState, p: &ProjectView) -> Option<AdaptiveColor> {
    match app.project_health_label(p).1 {
        ProjectSignal::Danger => Some(ui::status_danger_color()),
        ProjectSignal::Attention => Some(ui::status_pending_color()),
        ProjectSignal::Running => Some(ui::status_online_color()),
        ProjectSignal::Idle => None,
    }
}

/// Board column widths (v8 `.pb-row`): project · group, status line (flex), blocker, 7 days.
const BOARD_NAME_W: f32 = 200.0;
const BOARD_BLOCKER_W: f32 = 196.0;
const BOARD_SPARK_W: f32 = 64.0;

/// Quiet column header above the board (`项目 · 分组 | 现状 | 卡点 | 近 7 天`); `现状` and `卡点`
/// drop out while the `活页` narrows the board, as their cells do.
fn board_head(store: AppStore) -> impl IntoElement {
    let narrow = computed(move || {
        cfg!(target_os = "android")
            || os() == Os::Android
            || (store.stage_width.get() > 0.0 && store.stage_width.get() < 640.0)
            || store.read(|app| app.inspector.is_some())
    });
    let head = |label: &'static str| {
        text(label)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(ui::muted_fg)
    };
    view()
        .test_id("today-board-head")
        .flex_row()
        .items_center()
        .gap_4()
        .px_3()
        .py_1p5()
        .border_b_1()
        .border_color(ui::border_color)
        .child(
            view()
                .w(px(BOARD_NAME_W))
                .flex_shrink_0()
                .style_when(narrow, |s| s.flex_1().flex_shrink(1.0))
                .child(head("项目 · 分组")),
        )
        .child(when(
            move || !narrow.get(),
            move || view().flex_1().min_w(px(0.0)).child(head("现状")),
        ))
        .child(when(
            move || !narrow.get(),
            move || {
                view()
                    .test_id("today-board-head-blocker")
                    .w(px(BOARD_BLOCKER_W))
                    .flex_shrink_0()
                    .child(head("卡点"))
            },
        ))
        .child(
            view()
                .w(px(BOARD_SPARK_W))
                .flex_shrink_0()
                .items_end()
                .child(head("近 7 天")),
        )
}

fn project_board_row(store: AppStore, proj: ReadSignal<ProjectView>) -> impl IntoElement {
    let pid = proj.get_untracked().id;
    let pid_dot = pid.clone();
    let pid_line = pid.clone();
    let pid_press = pid.clone();
    let pid_run = pid.clone();
    let pid_unread = pid.clone();
    let pid_blk = pid.clone();
    let row_id = format!("today-project-{}", pid.0);
    let spark_id = format!("today-spark-{}", pid.0);
    let blocker_id = format!("today-blocker-{}", pid.0);
    let running_id = format!("today-running-{}", pid.0);
    let unread_id = format!("today-unread-{}", pid.0);

    let dot = computed(move || {
        store.read(|app| {
            app.session
                .store
                .projects
                .get(&pid_dot)
                .and_then(|p| project_dot(app, p))
        })
    });
    let running = computed(move || store.read(|app| app.running_threads_in_project(&pid_run)));
    let unread = computed(move || store.read(|app| app.project_unread_count(&pid_unread)));
    let blocker =
        computed(move || store.read(|app| app.latest_blocker_for_project(&pid_blk).cloned()));
    let dot_id = format!("today-dot-{}", pid.0);
    // With the `活页` open the board is narrow: drop the status line and blocker, shrink the name.
    let narrow = computed(move || {
        cfg!(target_os = "android")
            || os() == Os::Android
            || (store.stage_width.get() > 0.0 && store.stage_width.get() < 640.0)
            || store.read(|app| app.inspector.is_some())
    });

    clickable_row(
        &row_id,
        || false,
        move || store.open_project(pid_press.clone(), ProjectMode::Dossier),
        view()
            .flex_row()
            .items_center()
            .gap_4()
            .px_3()
            .py_3()
            .border_b_1()
            .border_color(ui::border_color)
            .child(
                view()
                    .w(px(BOARD_NAME_W))
                    .flex_shrink_0()
                    .min_w(px(120.0))
                    .style_when(narrow, |s| s.flex_1().flex_shrink(1.0))
                    .gap_0p5()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .child(
                                text(move || proj.with(|p| SharedString::from(p.name.clone())))
                                    .flex_shrink(1.0)
                                    .min_w(px(0.0))
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .number_of_lines(1)
                                    .text_color(ui::fg),
                            )
                            .child(when(
                                move || dot.with(Option::is_some),
                                move || {
                                    view().test_id(&dot_id).child(status_dot(move || {
                                        dot.get().unwrap_or_else(ui::muted_fg)
                                    }))
                                },
                            )),
                    )
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(
                                text(move || {
                                    proj.with(|p| {
                                        SharedString::from(
                                            p.group
                                                .as_deref()
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                                .unwrap_or(UNGROUPED_PROJECT_LABEL)
                                                .to_owned(),
                                        )
                                    })
                                })
                                .flex_shrink(1.0)
                                .min_w(px(0.0))
                                .number_of_lines(1)
                                .text_xs()
                                .text_color(ui::muted_fg),
                            )
                            .child(when(
                                move || unread.get() > 0,
                                move || {
                                    view()
                                        .test_id(&unread_id)
                                        .flex_row()
                                        .items_center()
                                        .gap_1()
                                        .flex_shrink_0()
                                        .child(text("·").text_xs().text_color(ui::muted_fg))
                                        .child(status_dot(ui::status_unread_color))
                                        .child(
                                            text(move || {
                                                SharedString::from(format!(
                                                    "新回复 {}",
                                                    unread.get()
                                                ))
                                            })
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .tabular_nums()
                                            .text_color(ui::status_unread_color),
                                        )
                                },
                            ))
                            .child(when(
                                move || running.get() > 0,
                                move || {
                                    view()
                                        .test_id(&running_id)
                                        .flex_row()
                                        .items_center()
                                        .gap_1()
                                        .flex_shrink_0()
                                        .child(text("·").text_xs().text_color(ui::muted_fg))
                                        .child(status_dot(ui::status_online_color))
                                        .child(
                                            text(move || {
                                                SharedString::from(format!(
                                                    "运行中 {}",
                                                    running.get()
                                                ))
                                            })
                                            .text_xs()
                                            .tabular_nums()
                                            .text_color(ui::status_online_color),
                                        )
                                },
                            )),
                    ),
            )
            .child(when(
                move || !narrow.get(),
                move || {
                    let pid_line = pid_line.clone();
                    let line_id = format!("today-status-line-{}", pid_line.0);
                    text(move || {
                        store.read(|app| {
                            app.session
                                .store
                                .projects
                                .get(&pid_line)
                                .map(|p| SharedString::from(app.project_status_line(p)))
                                .unwrap_or_default()
                        })
                    })
                    .test_id(&line_id)
                    .flex_1()
                    .min_w(px(0.0))
                    .text_sm()
                    .line_height(px(21.0))
                    .number_of_lines(2)
                    .text_color(ui::fg)
                },
            ))
            .child(when(
                move || !narrow.get(),
                move || {
                    let blocker_id = blocker_id.clone();
                    view()
                        .w(px(BOARD_BLOCKER_W))
                        .flex_shrink_0()
                        .child(when(
                            move || blocker.with(Option::is_some),
                            move || {
                                // Straight to the evidence in the `活页`, not into the dossier.
                                view()
                                    .test_id(&blocker_id)
                                    .role(AccessibilityRole::Button)
                                    .label("在活页看卡点")
                                    .min_h(px(32.0))
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .px_1p5()
                                    .py_1()
                                    .rounded(px(6.0))
                                    .hover(|s| s.bg(ui::status_pending_soft))
                                    .on_press(move || {
                                        if let Some(ev) = blocker.get_untracked() {
                                            store.open_event_inspector(ev);
                                        }
                                    })
                                    .child(status_dot(ui::status_pending_color))
                                    .child(
                                        text(move || {
                                            blocker.with(|b| {
                                                SharedString::from(
                                                    b.as_ref()
                                                        .map(event_headline)
                                                        .unwrap_or_default(),
                                                )
                                            })
                                        })
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .number_of_lines(1)
                                        .text_xs()
                                        .text_color(ui::fg),
                                    )
                            },
                        ))
                        .child(when(
                            move || blocker.with(Option::is_none),
                            || text("无卡点").px_1p5().text_xs().text_color(ui::muted_fg),
                        ))
                },
            ))
            .child(
                view()
                    .min_w(px(BOARD_SPARK_W))
                    .flex_shrink_0()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(when(
                        move || proj.with(|p| p.outbox_pending > 0),
                        move || {
                            view()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(6.0))
                                .bg(ui::status_pending_soft)
                                .child(
                                    text(move || {
                                        proj.with(|p| {
                                            SharedString::from(format!("待批 {}", p.outbox_pending))
                                        })
                                    })
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .tabular_nums()
                                    .text_color(ui::status_pending_color),
                                )
                        },
                    ))
                    .child(activity_strip(
                        &spark_id,
                        move || proj.with(|p| p.activity_7d.clone()),
                        move || store.read(|app| app.timeline_today()),
                    )),
            ),
    )
}

fn project_band(store: AppStore) -> impl IntoElement {
    let tab = computed(move || store.read(|app| app.today_board_tab));
    let projects = computed(move || {
        store.read(|app| {
            app.today_board_projects()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let total = computed(move || store.read(|app| app.session.store.projects.len()));
    let grouped = computed(move || {
        let mut groups: Vec<(String, Vec<ProjectView>)> = Vec::new();
        for p in projects.get() {
            let label = p
                .group
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(UNGROUPED_PROJECT_LABEL)
                .to_owned();
            match groups.last_mut() {
                Some(last) if last.0 == label => last.1.push(p),
                _ => groups.push((label, vec![p])),
            }
        }
        groups
    });

    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    let head = band_head(
        "项目",
        Some(total),
        view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .max_w(relative(1.0))
            .min_w(px(0.0))
            .style_when(is_mobile, |s| s.w_full())
            .children(TodayProjectTab::ALL.into_iter().map(move |t| {
                filter_pill(
                    t.test_id(),
                    move || {
                        store.read(|app| {
                            SharedString::from(match app.today_tab_count(t) {
                                Some(n) => format!("{} {n}", t.label()),
                                None => t.label().to_owned(),
                            })
                        })
                    },
                    move || tab.get() == t,
                    move || store.set_today_board_tab(t),
                )
            })),
    );

    let body = view()
        .child(when(
            move || projects.with(Vec::is_empty),
            move || {
                text(move || {
                    SharedString::from(match tab.get() {
                        TodayProjectTab::Attention => {
                            "暂时没有需要关注的项目。点「全部项目」查看所有进展。"
                        }
                        TodayProjectTab::ActiveToday => {
                            "今天还没有项目更新。点「全部项目」查看最近进展。"
                        }
                        _ => "还没有项目。点「新建项目」添加第一个项目。",
                    })
                })
                .test_id("today-board-empty")
                .text_sm()
                .text_color(ui::muted_fg)
            },
        ))
        .child(when(
            move || projects.with(|l| !l.is_empty()),
            move || board_head(store),
        ))
        .child(when(
            move || projects.with(|l| !l.is_empty()) && tab.get() != TodayProjectTab::ByGroup,
            move || {
                view().child(each(
                    projects,
                    |p: &ProjectView| p.id.0.clone(),
                    move |p, _| project_board_row(store, p),
                ))
            },
        ))
        .child(when(
            move || projects.with(|l| !l.is_empty()) && tab.get() == TodayProjectTab::ByGroup,
            move || {
                view().gap_3().child(each(
                    grouped,
                    |(g, _): &(String, Vec<ProjectView>)| g.clone(),
                    move |grp, _| {
                        let name = grp.get_untracked().0;
                        let items = computed(move || grp.with(|(_, ps)| ps.clone()));
                        view()
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_1p5()
                                    .px_1()
                                    .pt_2()
                                    .child(
                                        text(name)
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ui::muted_fg),
                                    )
                                    .child(eyebrow_text(move || {
                                        SharedString::from(items.with(Vec::len).to_string())
                                    })),
                            )
                            .child(each(
                                items,
                                |p: &ProjectView| p.id.0.clone(),
                                move |p, _| project_board_row(store, p),
                            ))
                    },
                ))
            },
        ));

    band("today-band-projects", head, body)
}

// ---------------------------------------------------------------- 未归项事件

/// `归入项目…`: a fixed-width dropdown grouped by project group (v8 `renderMiscSelects`). The list
/// pops over the page, so the row never grows however many projects there are; one choice files it.
fn assign_menu(store: AppStore, event_id: String) -> impl IntoElement {
    let clean = sanitize_id(&event_id);
    menu_select(
        &format!("misc-assign-{clean}"),
        "归入项目",
        "归入项目…",
        116.0,
        move || {
            store.read(|app| {
                app.all_project_groups()
                    .into_iter()
                    .flat_map(|(group, list)| {
                        list.into_iter().map(move |p| {
                            MenuOption::new(p.id.0.clone(), p.name.clone()).group(group.clone())
                        })
                    })
                    .collect()
            })
        },
        || None,
        move || store.read(|app| app.is_unpaired()),
        move |pid: &str| store.assign_misc_event(event_id.clone(), ProjectId::from(pid)),
    )
}

fn misc_band(store: AppStore) -> impl IntoElement {
    let events = computed(move || store.read(|app| app.unassigned_events.clone()));
    let count = computed(move || events.with(Vec::len));
    let head = band_head("未归项事件", Some(count), view());
    let body = view()
        .child(each(
            events,
            |e: &ProjectEventView| e.id.clone(),
            move |ev, _| {
                let init = ev.get_untracked();
                let clean = sanitize_id(&init.id);
                let id_sel = init.id.clone();
                view()
                    .test_id(&format!("misc-row-{clean}"))
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(ui::border_color)
                    .child(
                        view().flex_1().min_w(px(0.0)).child(accent_row(
                            &format!("misc-event-{clean}"),
                            move || ev.with(|e| ui::event_category_color(e.category)),
                            move || {
                                store.read(|app| {
                                    matches!(&app.inspector, Some(InspectorState::Event(e)) if e.id == id_sel)
                                })
                            },
                            move || store.open_event_inspector(ev.get_untracked()),
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .px_3()
                                .py_2p5()
                                .gap_0p5()
                                .child(
                                    text(move || ev.with(|e| SharedString::from(event_headline(e))))
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .number_of_lines(1)
                                        .text_color(ui::fg),
                                )
                                .child(when(
                                    move || ev.with(|e| event_distinct_summary(e).is_some()),
                                    move || {
                                        text(move || {
                                            ev.with(|e| {
                                                SharedString::from(
                                                    event_distinct_summary(e)
                                                        .unwrap_or_default()
                                                        .to_owned(),
                                                )
                                            })
                                        })
                                        .text_xs()
                                        .number_of_lines(1)
                                        .text_color(ui::muted_fg)
                                    },
                                ))
                                .child(eyebrow_text(move || {
                                    let (offset, today) = store.read(|app| {
                                        (app.timeline_utc_offset_minutes, app.timeline_today())
                                    });
                                    ev.with(|e| {
                                        SharedString::from(format!(
                                            "{} · {} {}",
                                            event_kind_label(e),
                                            format_day_label(local_day(e.occurred_at, offset), today),
                                            format_clock(e.occurred_at, offset)
                                        ))
                                    })
                                })),
                        )),
                    )
                    .child(
                        view()
                            .flex_shrink_0()
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .pr_1()
                            .child(assign_menu(store, init.id.clone()))
                            .child(quiet_button(
                                &format!("misc-dismiss-{clean}"),
                                "不归项",
                                || false,
                                move || store.read(|app| app.is_unpaired()),
                                move || store.dismiss_misc_event(init.id.clone()),
                            )),
                    )
            },
        ));
    band("today-band-misc", head, body)
}

/// Renders the `今日` folio route.
///
/// Entering `今日` always starts at the hero header, never part-way down the last visit's scroll.
pub(crate) fn today_view(store: AppStore) -> impl IntoElement {
    let scroll_ref = element_ref();
    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    nsh_core::element::after_render(move || scroll_ref.scroll_to_offset(px(0.0), false));
    scroll()
        .test_id("today-scroll")
        .element_ref(&scroll_ref)
        .flex_1()
        .bg(ui::surface_bg)
        .child(
            view()
                .w_full()
                .items_center()
                .style_when(is_mobile, |s| s.px_4().pt_5().pb_10())
                .style_when(!is_mobile, |s| s.px_6().pt_6().pb_12())
                .child(
                    view()
                        .w_full()
                        .max_w(px(FOLIO_MAX_W))
                        .style_when(is_mobile, |s| s.gap_7())
                        .style_when(!is_mobile, |s| s.gap_10())
                        .child(hero(store))
                        .child(decision_band(store))
                        .child(delegates_band(store))
                        .child(project_band(store))
                        .child(when(
                            move || store.read(|app| !app.unassigned_events.is_empty()),
                            move || misc_band(store),
                        ))
                        .child(daily_controls(store)),
                ),
        )
}

#[cfg(test)]
mod tests {
    use nsh_engine::{EngineConfig, Points, Root, Size};
    use nsh_testing::Headless;
    use ut_client::app_state::DesktopAppState;
    use ut_protocol::api::types::{AgentId, AgentSpec, LaneId, TaskId};
    use ut_protocol::api::views::{
        ProgressView, RunStatus, TaskStatus, ThreadKind, ThreadRelation, ThreadStatus,
    };

    use super::*;

    #[component]
    fn TodayCockpitTestApp() -> impl IntoElement {
        let mut state = DesktopAppState::new_connected_demo();
        let main_lane = LaneId::from(ut_protocol::api::policy::MAIN_LANE_ID);
        let child_lane = LaneId::from("task:t_today_1");
        let mut child = state
            .session
            .store
            .threads
            .get(&main_lane)
            .expect("main")
            .clone();
        child.id = child_lane.clone();
        child.kind = ThreadKind::Task;
        child.title = Some("核对发布回滚预案".into());
        child.task_id = Some(TaskId::from("t_today_1"));
        child.relation = Some(ThreadRelation::Delegate);
        child.parent_lane = Some(main_lane);
        child.status = ThreadStatus::Waiting;
        child.delegate_status = Some(TaskStatus::Waiting);
        child.last_run_status = Some(RunStatus::Done);
        child.delegate_agent = Some(AgentSpec {
            agent: AgentId::from("claude"),
            model: None,
            thinking: None,
        });
        state
            .session
            .store
            .threads
            .insert(child_lane.clone(), child);
        state.session.store.progress_by_lane.insert(
            child_lane,
            ProgressView {
                lane: LaneId::from("task:t_today_1"),
                version: 1,
                goal: "确认发布回滚步骤".into(),
                done: "已完成数据库迁移回滚检查，等待确认灰度窗口".into(),
                next: "发布前执行预演".into(),
                constraints: String::new(),
                updated_at: 200,
                updated_by: None,
            },
        );
        let store = AppStore::from_state(state);
        provide_context(store);
        today_view(store)
    }

    #[test]
    fn today_executive_pulse_and_delegates_band_surface_bigger_picture() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(1024.0), Points(960.0)),
            ..EngineConfig::new(Root::of::<TodayCockpitTestApp>())
        })
        .expect("today cockpit fixture");

        app.wait_for("id:today-executive-pulse")?;
        app.wait_for("id:today-pulse-blockers")?;
        app.wait_for("id:today-pulse-momentum")?;
        app.wait_for("id:today-pulse-deadlines")?;
        app.wait_for("id:today-pulse-projects")?;
        app.wait_for("id:today-band-delegates")?;
        app.wait_for("text:核对发布回滚预案")?;
        app.wait_for("text:/已完成数据库迁移回滚检查/")?;
        app.wait_for("id:today-delegate-split-task-t_today_1")?;
        Ok(())
    }
}
