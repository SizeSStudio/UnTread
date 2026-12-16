//! `今日` editorial folio, faithful to Direction A v8 (`renderTodayHome`): one 840pt column with
//! a hero header and four bands — `待你定夺` (the three-group approval queue, failed items first),
//! `早报`, the `项目` board (`需关注 | 今日有动静 | 全部项目 | 按分组`, 7-day activity), and
//! `未归项事件` with inline `归入项目`. Intentionally no chat composer; items open in the `活页`.

use nsh_core::{platform::Os, prelude::*};
use ut_client::app_state::{
    ApprovalQueueGroup, DesktopAppState, InspectorState, ProjectMode, ProjectSignal, SeatModalTab,
    TodayProjectTab, UNGROUPED_PROJECT_LABEL, civil_from_days, event_distinct_summary,
    event_headline, event_kind_label, format_channel, format_clock, format_component_state,
    format_day_label, format_deadline_countdown, format_kb_freshness, format_outbox_status,
    format_thread_status, format_waiting_kind, local_day,
};
use ut_protocol::api::types::{ApprovalId, OutboxId, ProjectId};
use ut_protocol::api::views::{
    ComponentState, DreamFileDiffSummary, DreamRunView, EntityKind, LearnedItemView,
    LearnedStatusView, OutboxStatus, OutboxView, ProjectEventView, ProjectView, ThreadStatus,
    ThreadView, WaitingKind, WaitingView, WaterLevelMode, WaterLevelView,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        ButtonTone, MenuOption, accent_row, action_button, activity_strip, clickable_row,
        danger_button, eyebrow_text, filter_pill, icon_label_button, menu_select, quiet_button,
        quiet_button_with_tooltip, section_heading, status_dot,
    },
    icons::Icon,
};

const FOLIO_MAX_W: f32 = 840.0;

/// `12 月 13 日 · 周日` for a local day index.
fn cn_day_label(day: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["周四", "周五", "周六", "周日", "周一", "周二", "周三"];
    let (_, m, d) = civil_from_days(day);
    format!("{m} 月 {d} 日 · {}", WEEKDAYS[day.rem_euclid(7) as usize])
}

/// Briefing eyebrow date; older hubs stored an internal `day-<n>` token instead of words.
fn briefing_date_label(app: &DesktopAppState) -> String {
    match &app.today_briefing {
        Some(b) if !b.date_label.trim().is_empty() && !b.date_label.starts_with("day-") => {
            b.date_label.clone()
        }
        Some(b) => cn_day_label(local_day(b.generated_at, app.timeline_utc_offset_minutes)),
        None => cn_day_label(app.timeline_today()),
    }
}

/// Briefing source in words; older hubs sent `hub live state`.
fn briefing_source_label(raw: &str) -> &str {
    match raw.trim() {
        "hub live state" | "" => "实时汇总",
        other => other,
    }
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

pub(crate) fn open_waiting_in_inspector(store: AppStore, w: &WaitingView) {
    if w.kind == WaitingKind::MailDeadline {
        if let Some(lane) = &w.lane {
            store.select_thread(lane.clone());
            return;
        }
        if let Some(pid) = &w.project_id {
            store.open_project(pid.clone(), ProjectMode::Dossier);
            return;
        }
    }
    let resolved_outbox = store.read_untracked(|app| resolve_waiting_outbox(app, w));
    if let Some(ob_id) = resolved_outbox {
        store.open_outbox_inspector(ob_id);
        return;
    }
    match w.target.entity {
        EntityKind::Approval => store.open_approval_inspector(ApprovalId(w.target.id.clone())),
        EntityKind::Outbox => store.open_outbox_inspector(OutboxId(w.target.id.clone())),
        EntityKind::Seat => store.open_seat_modal(SeatModalTab::Seat),
        _ => {
            if let Some(pid) = &w.project_id {
                store.open_project(pid.clone(), ProjectMode::Dossier);
            } else {
                store.select_waiting_item(w.id.clone());
            }
        }
    }
}

/// Failed / unknown outbox cards not already represented by a waiting item: surfaced first.
fn failed_outbox(app: &DesktopAppState) -> Vec<OutboxView> {
    let waiting = app.session.store.waiting_sorted();
    let mut list: Vec<OutboxView> = app
        .session
        .store
        .outbox
        .values()
        .filter(|o| matches!(o.status, OutboxStatus::Failed | OutboxStatus::Unknown))
        .filter(|o| {
            !waiting
                .iter()
                .any(|w| resolve_waiting_outbox(app, w).as_ref() == Some(&o.id))
        })
        .cloned()
        .collect();
    list.sort_by_key(|o| std::cmp::Reverse(o.updated_at));
    list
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
    view()
        .gap_2()
        .child(eyebrow_text(move || {
            store.read(|app| SharedString::from(briefing_date_label(app)))
        }))
        .child(
            text("今日")
                .test_id("route-title")
                .text_3xl()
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
                        .filter(|t| t.current_run.is_some() || t.status == ThreadStatus::Running)
                        .count();
                    let review = active.len().saturating_sub(running);
                    SharedString::from(if review > 0 {
                        format!(
                            "{waiting} 件事等你定夺 · {projects} 个项目 · {running} 条运行中 · {review} 条待复核"
                        )
                    } else {
                        format!(
                            "{waiting} 件事等你定夺 · {projects} 个项目 · {running} 条线程运行中"
                        )
                    })
                })
            })
            .test_id("today-summary")
            .text_base()
            .tabular_nums()
            .text_color(ui::fg),
        )
        .child(
            text(move || {
                store.read(|app| {
                    let attention = app.today_tab_count(TodayProjectTab::Attention).unwrap_or(0);
                    let active = app.today_tab_count(TodayProjectTab::ActiveToday).unwrap_or(0);
                    let mut parts = vec![format!("{attention} 个需关注，{active} 个今日有动静")];
                    if let Some(status) = &app.session.store.hub_status {
                        for c in &status.components {
                            if matches!(c.state, ComponentState::Degraded | ComponentState::Down) {
                                parts.push(format!(
                                    "{} {}{}",
                                    c.name,
                                    format_component_state(c.state),
                                    c.detail
                                        .as_deref()
                                        .map(|d| format!("（{d}）"))
                                        .unwrap_or_default()
                                ));
                            }
                        }
                    }
                    SharedString::from(parts.join(" · "))
                })
            })
            .test_id("today-lede-soft")
            .text_sm()
            .tabular_nums()
            .text_color(ui::muted_fg),
        )
}

// ---------------------------------------------------------------- Band 1 · 待你定夺

fn failed_outbox_row(store: AppStore, ob: ReadSignal<OutboxView>) -> impl IntoElement {
    let id = ob.get_untracked().id;
    let clean = sanitize_id(&id.0);
    let id_open = id.clone();
    let id_retry = id.clone();
    let id_can = id.clone();
    let id_discard = id.clone();
    let id_can_discard = id.clone();
    let id_dismiss = id.clone();
    let id_has_dismiss = id.clone();
    view()
        .test_id(&format!("today-failed-{clean}"))
        .flex_row()
        .items_stretch()
        .border_l(px(3.0))
        .border_l_color(ui::status_danger_color)
        .border_b_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_1()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .px_4()
                .py_3()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_1p5()
                        .child(
                            text(move || {
                                ob.with(|o| {
                                    let state = if o.status == OutboxStatus::Unknown {
                                        "送达情况待核实"
                                    } else {
                                        "发送失败"
                                    };
                                    SharedString::from(format!("{state} · {}", o.target.display))
                                })
                            })
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .number_of_lines(1)
                            .text_color(ui::fg),
                        )
                        .child(
                            text(move || {
                                ob.with(|o| {
                                    let reason = o
                                        .error
                                        .as_ref()
                                        .map(|e| e.reason.clone())
                                        .unwrap_or_default();
                                    SharedString::from(format!(
                                        "{} · {} · {reason}",
                                        format_channel(o.channel),
                                        format_outbox_status(o.status)
                                    ))
                                })
                            })
                            .text_xs()
                            .number_of_lines(1)
                            .text_color(ui::muted_fg),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(quiet_button(
                            &format!("today-failed-open-{clean}"),
                            "核对",
                            || false,
                            || false,
                            move || store.open_outbox_inspector(id_open.clone()),
                        ))
                        .child(action_button(
                            &format!("today-retry-{clean}"),
                            move || {
                                ob.with(|o| {
                                    if o.status == OutboxStatus::Unknown {
                                        "重试（可能重复）"
                                    } else {
                                        "重试"
                                    }
                                })
                            },
                            true,
                            move || !store.read(|app| app.can_retry_outbox(&id_can)),
                            move || store.retry_outbox(id_retry.clone()),
                        ))
                        .child(danger_button(
                            &format!("today-discard-failed-{clean}"),
                            "删除",
                            move || !store.read(|app| app.can_discard_outbox(&id_can_discard)),
                            move || store.discard_outbox(id_discard.clone()),
                        ))
                        .child(when(
                            move || {
                                store.read(|app| {
                                    app.failed_or_unknown_write_for_outbox(&id_has_dismiss)
                                        .is_some()
                                })
                            },
                            move || {
                                let id_dismiss = id_dismiss.clone();
                                quiet_button(
                                    &format!("today-dismiss-{}", sanitize_id(&id_dismiss.0)),
                                    "清除提示",
                                    || false,
                                    || false,
                                    move || {
                                        if let Some((op, _, _)) = store.read_untracked(|app| {
                                            app.failed_or_unknown_write_for_outbox(&id_dismiss)
                                        }) {
                                            store.dismiss_failed_write(op);
                                        }
                                    },
                                )
                            },
                        )),
                ),
        )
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
            if let Some(ob_id) = resolve_waiting_outbox(app, &w) {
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
        .items_stretch()
        .border_l(px(3.0))
        .border_l_color(move || w_sig.with(waiting_accent))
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
                .flex_1()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .px_4()
                .py_3()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_0p5()
                        .child(
                            text(move || w_sig.with(|w| SharedString::from(w.title.clone())))
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .number_of_lines(1)
                                .text_color(ui::fg),
                        )
                        .child(
                            text(move || {
                                let w = w_sig.get();
                                store.read(|app| {
                                    let mut parts = vec![format_waiting_kind(w.kind).to_owned()];
                                    if let Some(due_at) = w.due_at {
                                        parts.push(format_deadline_countdown(
                                            due_at,
                                            current_epoch_ms(),
                                            w.silent_consent,
                                        ));
                                    } else if w.silent_consent {
                                        parts.push("超期视为无异议".to_owned());
                                    }
                                    if let Some(p) = w
                                        .project_id
                                        .as_ref()
                                        .and_then(|pid| app.session.store.projects.get(pid))
                                    {
                                        parts.push(p.name.clone());
                                    }
                                    if let Some(detail) =
                                        w.detail.as_deref().map(str::trim).filter(|s| !s.is_empty())
                                    {
                                        parts.push(detail.to_owned());
                                    }
                                    if let Some(ob) = resolve_waiting_outbox(app, &w)
                                        .and_then(|id| app.session.store.outbox.get(&id))
                                    {
                                        parts.push(format!(
                                            "{} → {}",
                                            format_channel(ob.channel),
                                            ob.target.display
                                        ));
                                    }
                                    SharedString::from(parts.join(" · "))
                                })
                            })
                            .text_xs()
                            .number_of_lines(1)
                            .text_color(ui::muted_fg),
                        ),
                )
                .child(
                    view()
                        .flex_row()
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
                                            if let (Some(eid), Some(name)) = (
                                                parse_mail_event_id(&w),
                                                w.suggested_project.clone(),
                                            ) {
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
                                    resolve_waiting_outbox(app, &w)
                                        .is_some_and(|ob_id| app.can_discard_outbox(&ob_id))
                                })
                            },
                            {
                                let clean = clean.clone();
                                move || {
                                    danger_button(
                                        &format!("today-discard-outbox-{clean}"),
                                        "删除",
                                        move || {
                                            let w = w_sig.get();
                                            store.read(|app| {
                                                resolve_waiting_outbox(app, &w).is_none_or(
                                                    |ob_id| !app.can_discard_outbox(&ob_id),
                                                )
                                            })
                                        },
                                        move || {
                                            let w = w_sig.get_untracked();
                                            if let Some(ob_id) = store.read_untracked(|app| {
                                                resolve_waiting_outbox(app, &w)
                                            }) {
                                                store.discard_outbox(ob_id);
                                            }
                                        },
                                    )
                                }
                            },
                        ))
                        .child(quiet_button(
                            &btn_tid,
                            move || {
                                let w = w_sig.get();
                                if w.kind == WaitingKind::MailDeadline {
                                    return SharedString::from(if w.lane.is_some() {
                                        "看预研 →"
                                    } else {
                                        "查看 →"
                                    });
                                }
                                store.read(|app| {
                                    match resolve_waiting_outbox(app, &w)
                                        .and_then(|id| app.session.store.outbox.get(&id))
                                    {
                                        Some(ob) if ob.draft_version > 1 => SharedString::from(
                                            format!("核对 v{} →", ob.draft_version),
                                        ),
                                        Some(_) => SharedString::from("核对并发出 →"),
                                        None => SharedString::from("处理 →"),
                                    }
                                })
                            },
                            move || is_selected.get(),
                            || false,
                            move || {
                                let w = w_sig.get_untracked();
                                open_waiting_in_inspector(store, &w);
                            },
                        )),
                ),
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
    let failed = computed(move || store.read(failed_outbox));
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
    let total = computed(move || waiting_items.with(Vec::len) + failed.with(Vec::len));

    let is_android = cfg!(target_os = "android") || os() == Os::Android;
    let head = band_head(
        "待你定夺",
        Some(total),
        view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .style_when(is_android, |s| s.w_full().min_w(px(0.0)))
            .child(eyebrow_text(if is_android {
                "点开在活页核对，可让 AI 改稿，确认后亲手发出"
            } else {
                "点开在右侧活页核对，可让 AI 改稿，确认后亲手发出"
            }))
            .child(quiet_button(
                "nav-waiting",
                "分类队列",
                || false,
                || false,
                move || store.open_waiting(),
            )),
    );

    let body = view()
        .test_id("approval-queue-groups")
        .gap_1()
        .child(when(
            move || groups.with(Vec::is_empty),
            || {
                text("今天没有待确认或待回复的事项。往下看早报了解项目进展。")
                    .test_id("today-decisions-empty")
                    .text_sm()
                    .text_color(ui::muted_fg)
            },
        ))
        // Group 1 · 需要我决定: failed sends first, then waiting cards.
        .child(each(
            computed(move || needs_you.get().into_iter().collect::<Vec<_>>()),
            |g: &ApprovalQueueGroup| g.id,
            move |g, _| {
                view().child(group_header(g)).child(
                    view()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .overflow_hidden()
                        .child(each(
                            failed,
                            |o: &OutboxView| o.id.0.clone(),
                            move |ob, _| failed_outbox_row(store, ob),
                        ))
                        .child(each(
                            waiting_items,
                            |w: &WaitingView| w.id.clone(),
                            move |w, _| waiting_row(store, w),
                        )),
                )
            },
        ))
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
                view()
                    .child(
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
                    )
                    .child(when(
                        move || show_done.get(),
                        move || {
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
                            ))
                        },
                    ))
            },
        ));

    band("today-band-decisions", head, body)
}

// ---------------------------------------------------------------- Band 2 · 早报

fn briefing_band(store: AppStore) -> impl IntoElement {
    let has_briefing = computed(move || store.read(|app| app.today_briefing.is_some()));
    let refreshing = computed(move || store.read(|app| app.briefing_refreshing));
    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    let head = band_head(
        "早报",
        None,
        view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .max_w(relative(1.0))
            .min_w(px(0.0))
            .style_when(is_mobile, |s| s.w_full())
            .child(eyebrow_text(move || {
                store.read(|app| {
                    SharedString::from(
                        app.today_briefing
                            .as_ref()
                            .map(|b| {
                                format!(
                                    "{} 生成 · {}",
                                    format_clock(b.generated_at, app.timeline_utc_offset_minutes),
                                    briefing_source_label(&b.source_label)
                                )
                            })
                            .unwrap_or_default(),
                    )
                })
            }))
            .child(when(
                move || {
                    store.read(|app| {
                        app.today_briefing
                            .as_ref()
                            .is_some_and(|b| b.must_reply_count > 0)
                    })
                },
                move || {
                    view()
                        .test_id("briefing-must-reply")
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .bg(ui::status_pending_soft)
                        .child(
                            text(move || {
                                store.read(|app| {
                                    SharedString::from(format!(
                                        "需回复 {}",
                                        app.today_briefing
                                            .as_ref()
                                            .map_or(0, |b| b.must_reply_count)
                                    ))
                                })
                            })
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .tabular_nums()
                            .text_color(ui::status_pending_color),
                        )
                },
            ))
            .child(when(
                move || has_briefing.get(),
                move || {
                    icon_label_button(
                        "briefing-refresh-btn",
                        Icon::Refresh,
                        move || {
                            SharedString::from(if refreshing.get() {
                                "刷新中…"
                            } else {
                                "刷新早报"
                            })
                        },
                        "",
                        ButtonTone::Quiet,
                        || false,
                        move || refreshing.get() || store.read(|app| app.is_unpaired()),
                        move || store.refresh_briefing(),
                    )
                },
            )),
    );

    let body = view()
        .gap_2()
        .child(water_level_strip(store))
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
                        text("点「生成早报」，汇总今天的卡点、待回复和外发事项。")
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
        ))
        .child(dream_diff_card(store))
        .child(learned_strip(store));

    band("today-band-briefing", head, body)
}

// ---------------------------------------------------------------- 早报 · 魂层（水位、昨晚记忆、学到的）

/// Water level as the hub last reported it: the soul status if loaded, else the briefing's copy.
fn current_water_level(app: &DesktopAppState) -> Option<WaterLevelView> {
    app.soul_status
        .as_ref()
        .map(|s| s.water_level.clone())
        .or_else(|| app.today_briefing.as_ref().and_then(|b| b.water_level.clone()))
}

/// Last night's `dream` diff, unless it has been rolled back (by any copy the client holds).
fn pending_dream_diff(app: &DesktopAppState) -> Option<DreamRunView> {
    let run = app
        .today_briefing
        .as_ref()
        .and_then(|b| b.dream_diff.clone())
        .or_else(|| app.soul_status.as_ref().and_then(|s| s.latest_dream.clone()))?;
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
    let is_rest = move || level.with(|l| l.as_ref().is_some_and(|l| l.mode == WaterLevelMode::Rest));
    let buffered = computed(move || {
        store.read(|app| app.today_briefing.as_ref().map_or(0, |b| b.buffered_night_count))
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
                            move || SharedString::from(if is_rest() { "恢复常态" } else { "切至省心" }),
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

fn dream_file_row(file: ReadSignal<DreamFileDiffSummary>, expanded: Signal<bool>) -> impl IntoElement {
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
                                        if let Some(id) =
                                            run.with_untracked(|r| r.as_ref().map(|r| r.run_id.clone()))
                                        {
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
                                r.as_ref().map(|r| r.summary_line.clone()).unwrap_or_default(),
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

// ---------------------------------------------------------------- Band 3 · 项目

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

// ---------------------------------------------------------------- Band 4 · 未归项事件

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
                app.grouped_projects()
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
    let head = band_head(
        "未归项事件",
        Some(count),
        eyebrow_text("选择所属项目，或点「不归项」收起事件"),
    );
    let body = view()
        .child(when(
            move || events.with(Vec::is_empty),
            move || {
                text("目前没有待归类的事件。可到项目时间线查看已归类的记录。")
                .test_id("misc-empty")
                .text_sm()
                .text_color(ui::muted_fg)
            },
        ))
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
                .style_when(!is_mobile, |s| s.px_6().pt_10().pb_12())
                .child(
                    view()
                        .w_full()
                        .max_w(px(FOLIO_MAX_W))
                        .style_when(is_mobile, |s| s.gap_7())
                        .style_when(!is_mobile, |s| s.gap_10())
                    .child(hero(store))
                    .child(decision_band(store))
                    .child(briefing_band(store))
                    .child(project_band(store))
                    .child(misc_band(store))
                    .child(when(
                        move || store.read(|app| app.kb_overview.is_some()),
                        move || {
                            let mobile = cfg!(target_os = "android") || os() == Os::Android;
                            view()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap_3()
                                .child(eyebrow_text(move || {
                                    store.read(|app| {
                                        app.kb_overview
                                            .as_ref()
                                            .map(|o| {
                                                SharedString::from(format!(
                                                    "知识库 · {} 篇文档 · {}",
                                                    o.documents,
                                                    format_kb_freshness(&o.freshness)
                                                ))
                                            })
                                            .unwrap_or_default()
                                    })
                                }))
                                .when(!mobile, |v| {
                                    v.child(action_button(
                                        "today-open-knowledge",
                                        "搜索知识库",
                                        false,
                                        || false,
                                        move || store.open_knowledge(),
                                    ))
                                })
                        },
                    )),
            ),
        )
}
