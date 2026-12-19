//! Global `等你 N` queue and interactive approval / glance / ask / review / auth-retry cards (12 §5.1).

use nsh_core::{keymap::When, platform::Os, prelude::*};
use ut_client::app_state::{
    DesktopAppState, WaitingFilter, civil_from_days, format_approval_status, format_clock,
    format_deadline_countdown, format_identity, format_review_verdict,
    local_day,
};
use ut_protocol::api::Decision;
use ut_protocol::api::types::{ApprovalId, OutboxId, TsMs};
use ut_protocol::api::views::{
    ApprovalKind, ApprovalOption, ApprovalStatus, ApprovalView, EntityKind, Identity, OutboxStatus,
    SnoozeOptionView, SnoozePresetKind, WaitingKind, WaitingView,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        action_button, chip_button, danger_button, empty_state, eyebrow_text, icon_button,
        ime_input_field_with_ref, pill_badge, sidebar_row, tab_button, text_field,
    },
    icons::Icon,
    markdown::streaming_markdown_view,
};

// ---------------------------------------------------------------- 3-tier snooze (DESIGN §触1.1)

/// Where a snooze row renders; the queue and the `活页` carry different test ids.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnoozeHost {
    Waiting,
    Inspector,
}

/// Wire name of a preset (`tonight` / `tomorrow_morning` / `next_monday`), used in test ids.
const fn snooze_preset_key(preset: SnoozePresetKind) -> &'static str {
    match preset {
        SnoozePresetKind::Tonight => "tonight",
        SnoozePresetKind::TomorrowMorning => "tomorrow_morning",
        SnoozePresetKind::NextMonday => "next_monday",
    }
}

/// `HH:MM` today, `明天 HH:MM`, else `M 月 D 日 HH:MM`, in the timeline time zone.
fn format_snooze_until(until: TsMs, app: &DesktopAppState) -> String {
    let offset = app.timeline_utc_offset_minutes;
    let clock = format_clock(until, offset);
    let day = local_day(until, offset);
    match day - app.timeline_today() {
        0 => clock,
        1 => format!("明天 {clock}"),
        _ => {
            let (_, m, d) = civil_from_days(day);
            format!("{m} 月 {d} 日 {clock}")
        }
    }
}

/// The pending approval's `等你` entry, which carries the snooze state and presets.
fn approval_waiting(app: &DesktopAppState, approval_id: &ApprovalId) -> Option<WaitingView> {
    app.session
        .store
        .waiting
        .get(&format!("approval:{approval_id}"))
        .cloned()
}

/// `已暂缓至 …` pill plus quiet `今晚 20:00` / `明早 08:30` / `下周一 08:30` chips for a pending card.
pub(crate) fn snooze_row(
    store: AppStore,
    approval_id: ApprovalId,
    host: SnoozeHost,
) -> impl IntoElement {
    let aid = approval_id.clone();
    let item = computed(move || store.read(|app| approval_waiting(app, &aid)));
    let aid = approval_id.clone();
    let is_pending = computed(move || {
        store.read(|app| {
            app.session
                .store
                .approvals
                .get(&aid)
                .is_some_and(|a| a.status == ApprovalStatus::Pending)
        })
    });
    let options = computed(move || {
        item.with(|w| w.as_ref().map(|w| w.snooze_options.clone()).unwrap_or_default())
    });
    let snoozed_id = match host {
        SnoozeHost::Waiting => format!("waiting-snoozed-{approval_id}"),
        SnoozeHost::Inspector => "inspector-snoozed".to_owned(),
    };
    when(
        move || is_pending.get() && options.with(|o| !o.is_empty()),
        move || {
            let snoozed_id = snoozed_id.clone();
            let aid = approval_id.clone();
            view()
                .test_id(match host {
                    SnoozeHost::Waiting => "waiting-snooze-row",
                    SnoozeHost::Inspector => "inspector-snooze-row",
                })
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(eyebrow_text("暂缓提醒"))
                .child(when(
                    move || item.with(|w| w.as_ref().is_some_and(|w| w.snoozed_until.is_some())),
                    move || {
                        view().test_id(&snoozed_id).child(pill_badge(
                            move || {
                                store.read(|app| {
                                    let until =
                                        item.with(|w| w.as_ref().and_then(|w| w.snoozed_until));
                                    SharedString::from(until.map_or_else(String::new, |t| {
                                        format!("已暂缓至 {}", format_snooze_until(t, app))
                                    }))
                                })
                            },
                            false,
                        ))
                    },
                ))
                .child(each(
                    options,
                    |o: &SnoozeOptionView| snooze_preset_key(o.preset).to_owned(),
                    move |opt, _| {
                        // Rows are keyed by preset, which never changes for the row.
                        let preset = opt.with_untracked(|o| o.preset);
                        let key = snooze_preset_key(preset);
                        let test_id = match host {
                            SnoozeHost::Waiting => format!("waiting-snooze-{aid}-{key}"),
                            SnoozeHost::Inspector => format!("inspector-snooze-{key}"),
                        };
                        let aid = aid.clone();
                        chip_button(
                            &test_id,
                            move || opt.with(|o| SharedString::from(o.label.clone())),
                            move || store.read(DesktopAppState::is_unpaired),
                            move || store.snooze_waiting_item(aid.clone(), preset),
                        )
                    },
                ))
        },
    )
}

/// Renders an interactive approval / ask / glance / review card with optimistic-lock conflict and
/// stale-banner guards (reused by both the `等你 N` queue and the right-hand `活页` inspector).
pub(crate) fn approval_detail_card(store: AppStore, approval_id: ApprovalId) -> impl IntoElement {
    let aid_title = approval_id.clone();
    let aid_meta = approval_id.clone();
    let aid_detail = approval_id.clone();
    let aid_conflict = approval_id.clone();
    let aid_stale = approval_id.clone();
    let aid_stale_banner = approval_id.clone();
    let aid_ack_conflict = approval_id.clone();
    let aid_offline = approval_id.clone();
    let aid_inflight = approval_id.clone();
    let aid_busy = approval_id.clone();
    let aid_unknown = approval_id.clone();
    let aid_status = approval_id.clone();
    let aid_send = approval_id.clone();
    let aid_glance = approval_id.clone();
    let aid_ask = approval_id.clone();
    let aid_review = approval_id.clone();
    let aid_outbox_sim = approval_id.clone();

    let kind = computed(move || {
        store.read(|app| app.session.store.approvals.get(&aid_send).map(|a| a.kind))
    });
    let is_pending = computed(move || {
        store.read(|app| {
            app.session
                .store
                .approvals
                .get(&aid_status)
                .is_some_and(|a| a.status == ut_protocol::api::views::ApprovalStatus::Pending)
        })
    });
    let has_conflict = computed(move || {
        store.read(|app| {
            app.conflict_notice
                .as_ref()
                .is_some_and(|c| c.approval_id == aid_conflict)
        })
    });
    let is_stale = computed(move || store.read(|app| app.approval_is_stale(&aid_stale)));
    let is_queued_offline =
        computed(move || store.read(|app| app.is_approval_queued_offline(&aid_offline)));
    let is_in_flight = computed(move || store.read(|app| app.is_approval_in_flight(&aid_inflight)));
    let is_busy = computed(move || store.read(|app| app.is_approval_busy(&aid_busy)));
    let failed_write =
        computed(move || store.read(|app| app.failed_or_unknown_write_for_approval(&aid_unknown)));
    let banner_list = computed(move || {
        store
            .read(|app| app.approval_banner_snapshot(&aid_stale_banner))
            .into_iter()
            .collect::<Vec<_>>()
    });
    let detail_memo = computed(move || store.read(|app| app.approval_rendered_detail(&aid_detail)));

    view()
        .p_5()
        .gap_4()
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
                .child(
                    text(move || {
                        store.read(|app| {
                            app.session
                                .store
                                .approvals
                                .get(&aid_title)
                                .map(|a| SharedString::from(a.title.clone()))
                                .unwrap_or_default()
                        })
                    })
                    .test_id("approval-card-title")
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    .text_color(ui::fg),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(when(
                            move || is_queued_offline.get(),
                            || pill_badge("待联网后发出", true),
                        ))
                        .child(when(
                            move || is_in_flight.get(),
                            || pill_badge("提交中…", true),
                        ))
                        .child(when(
                            move || failed_write.with(Option::is_some),
                            move || {
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_1()
                                    .child(pill_badge(
                                        move || {
                                            failed_write.with(|fw| match fw {
                                                Some((_, true, _)) => {
                                                    SharedString::from("结果不明")
                                                }
                                                Some((_, false, _)) => {
                                                    SharedString::from("提交失败")
                                                }
                                                None => SharedString::default(),
                                            })
                                        },
                                        true,
                                    ))
                                    .child(action_button(
                                        "dismiss-failed-approval-btn",
                                        "清除提示",
                                        false,
                                        || false,
                                        move || {
                                            if let Some((op_id, _, _)) =
                                                failed_write.get_untracked()
                                            {
                                                store.dismiss_failed_write(op_id);
                                            }
                                        },
                                    ))
                            },
                        ))
                        .child(pill_badge(
                            move || {
                                store.read(|app| {
                                    let Some(a) = app.session.store.approvals.get(&aid_meta) else {
                                        return SharedString::default();
                                    };
                                    let rendered_v = app
                                        .approval_rendered_version(&aid_meta)
                                        .unwrap_or(a.draft_version);
                                    let id_str = a.identity.map(format_identity).unwrap_or("确认");
                                    let fwd = if a.forwarded {
                                        " · 已转交新席位"
                                    } else {
                                        ""
                                    };
                                    SharedString::from(format!(
                                        "{id_str} · v{rendered_v} · {}{fwd}",
                                        format_approval_status(a.status)
                                    ))
                                })
                            },
                            true,
                        )),
                ),
        )
        .child(each(
            banner_list,
            |(v, _, is_conflict): &(u32, String, bool)| format!("{is_conflict}:{v}"),
            move |banner, _| {
                // Capture the exact rendered banner version into the button closure (Round 3 #8)
                // so clicking confirm NEVER reads a newer store version that the user hasn't seen.
                let (rendered_v, rendered_text, is_conflict) = banner.get_untracked();
                let ack_id = aid_ack_conflict.clone();
                let prefix = if is_conflict {
                    format!("草稿冲突（最新版 v{rendered_v}）：{rendered_text}")
                } else {
                    format!("草稿已被外部更新（最新版 v{rendered_v}）：{rendered_text}")
                };
                view()
                    .p_3()
                    .gap_2()
                    .rounded(ui::radius)
                    .border_1()
                    .border_color(ui::border_color)
                    .bg(ui::surface_bg)
                    .child(
                        text(prefix)
                            .test_id("conflict-banner")
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::fg),
                    )
                    .child(action_button(
                        "conflict-ack-btn",
                        "我已看过最新版",
                        true,
                        || false,
                        move || {
                            store.acknowledge_approval_version(ack_id.clone(), rendered_v);
                        },
                    ))
            },
        ))
        .child(
            view()
                .p_4()
                .rounded(ui::radius)
                .bg(ui::surface_bg)
                .border_1()
                .border_color(ui::border_color)
                .child(streaming_markdown_view(move || detail_memo.get(), || false)),
        )
        .child(when(
            move || matches!(kind.get(), Some(ApprovalKind::Send | ApprovalKind::Plan)),
            move || {
                let id_approve = approval_id.clone();
                let id_allow_bot = approval_id.clone();
                let id_allow_check = approval_id.clone();
                let guard_id = approval_id.clone();
                let guard_id_allow = approval_id.clone();
                let id_reject = approval_id.clone();
                let id_reject_submit = approval_id.clone();
                let id_rej_val = approval_id.clone();
                let id_rej_chg = approval_id.clone();
                let id_sim = aid_outbox_sim.clone();
                let reject_ref = element_ref();
                let seen_reject_tick = stored(store.waiting_reject_focus_tick.get_untracked());
                effect(move || {
                    let tick = store.waiting_reject_focus_tick.get();
                    let bumped = seen_reject_tick.with(|seen| {
                        let changed = *seen != tick;
                        *seen = tick;
                        changed
                    });
                    if bumped {
                        nsh_core::element::after_render(move || reject_ref.focus());
                    }
                });
                view()
                    .gap_2()
                    .child(ime_input_field_with_ref(
                        "appr-reject-reason-input",
                        "可选：填写拒绝理由（按 R 聚焦，回车确认拒绝）…",
                        reject_ref,
                        move || is_busy.get() || !is_pending.get(),
                        move || {
                            store.read(|app| {
                                app.approval_reject_reasons
                                    .get(&id_rej_val)
                                    .cloned()
                                    .unwrap_or_default()
                            })
                        },
                        move |v| store.set_approval_reject_reason(id_rej_chg.clone(), v.to_owned()),
                        move |_| {
                            if is_busy.get_untracked() || !is_pending.get_untracked() {
                                return;
                            }
                            let (ver, reason) = store.read_untracked(|app| {
                                let v = app.approval_rendered_version(&id_reject_submit);
                                let r = app
                                    .approval_reject_reasons
                                    .get(&id_reject_submit)
                                    .map(|s| s.trim().to_owned())
                                    .filter(|s| !s.is_empty());
                                (v, r)
                            });
                            store.decide_approval_at_version(
                                id_reject_submit.clone(),
                                Decision::Reject { reason },
                                ver,
                            );
                        },
                    ))
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .gap_2()
                            .child(action_button(
                                "appr-approve-btn",
                                move || SharedString::from(if kind.get() == Some(ApprovalKind::Plan) {
                                    "批准计划"
                                } else {
                                    "批准发送"
                                }),
                                true,
                                move || {
                                    has_conflict.get()
                                        || is_stale.get()
                                        || is_busy.get()
                                        || !is_pending.get()
                                        || (kind.get() == Some(ApprovalKind::Send)
                                            && !store.read(|app| app.can_approve_send_card(&guard_id)))
                                },
                                move || {
                                    let ver = store.read_untracked(|app| {
                                        app.approval_rendered_version(&id_approve)
                                    });
                                    store.decide_approval_at_version(
                                        id_approve.clone(),
                                        Decision::Approve { text: None },
                                        ver,
                                    )
                                },
                            ))
                            .child(when(
                                move || {
                                    kind.get() == Some(ApprovalKind::Send)
                                        && store.read(|app| {
                                            app.session
                                                .store
                                                .approvals
                                                .get(&id_allow_check)
                                                .and_then(|a| a.outbox_id.as_ref())
                                                .and_then(|oid| app.session.store.outbox.get(oid))
                                                .is_some_and(|ob| ob.identity == Identity::Bot)
                                        })
                                },
                                move || {
                                    let id_allow = id_allow_bot.clone();
                                    let guard_allow = guard_id_allow.clone();
                                    action_button(
                                        "appr-approve-allow-bot-btn",
                                        "批准并此后免批",
                                        false,
                                        move || {
                                            has_conflict.get()
                                                || is_stale.get()
                                                || is_busy.get()
                                                || !is_pending.get()
                                                || !store.read(|app| {
                                                    app.can_approve_send_card(&guard_allow)
                                                })
                                        },
                                        move || {
                                            let ver = store.read_untracked(|app| {
                                                app.approval_rendered_version(&id_allow)
                                            });
                                            store.decide_approval_at_version(
                                                id_allow.clone(),
                                                Decision::ApproveAndAllowBot { text: None },
                                                ver,
                                            )
                                        },
                                    )
                                },
                            ))
                            .child(action_button(
                                "appr-reject-btn",
                                "拒绝",
                                false,
                                move || is_busy.get() || !is_pending.get(),
                                move || {
                                    let (ver, reason) = store.read_untracked(|app| {
                                        let v = app.approval_rendered_version(&id_reject);
                                        let r = app
                                            .approval_reject_reasons
                                            .get(&id_reject)
                                            .map(|s| s.trim().to_owned())
                                            .filter(|s| !s.is_empty());
                                        (v, r)
                                    });
                                    store.decide_approval_at_version(
                                        id_reject.clone(),
                                        Decision::Reject { reason },
                                        ver,
                                    )
                                },
                            ))
                            .child(when(
                                move || store.read(|app| app.show_demo_controls),
                                move || {
                                    let id_s = id_sim.clone();
                                    action_button(
                                        "appr-sim-conflict-btn",
                                        "模拟外部改稿冲突",
                                        false,
                                        || false,
                                        move || {
                                            if let Some(ob_id) = store.read_untracked(|app| {
                                                app.session
                                                    .store
                                                    .approvals
                                                    .get(&id_s)
                                                    .and_then(|a| a.outbox_id.clone())
                                            }) {
                                                store.simulate_stale_conflict(ob_id);
                                            }
                                        },
                                    )
                                },
                            )),
                    )
            },
        ))
        .child(when(
            move || matches!(kind.get(), Some(ApprovalKind::Glance)),
            move || {
                let id_opts = aid_glance.clone();
                let opts = computed(move || {
                    store.read(|app| {
                        app.session
                            .store
                            .approvals
                            .get(&id_opts)
                            .map(|a| a.options.clone())
                            .unwrap_or_default()
                    })
                });
                let id_choose = aid_glance.clone();
                view().flex_row().flex_wrap().gap_2().child(each(
                    opts,
                    |o: &ApprovalOption| o.id.clone(),
                    move |opt, _| {
                        let opt_id = opt.get_untracked().id;
                        let opt_label = opt.get_untracked().label;
                        let btn_id = format!("appr-opt-{opt_id}");
                        let aid = id_choose.clone();
                        action_button(
                            &btn_id,
                            opt_label,
                            false,
                            move || is_busy.get() || !is_pending.get(),
                            move || {
                                let ver =
                                    store.read_untracked(|app| app.approval_rendered_version(&aid));
                                store.decide_approval_at_version(
                                    aid.clone(),
                                    Decision::Choose {
                                        option: opt_id.clone(),
                                    },
                                    ver,
                                )
                            },
                        )
                    },
                ))
            },
        ))
        .child(when(
            move || matches!(kind.get(), Some(ApprovalKind::Ask)),
            move || {
                let id_val = aid_ask.clone();
                let id_chg = aid_ask.clone();
                let id_btn = aid_ask.clone();
                let id_dis = aid_ask.clone();
                view()
                    .gap_2()
                    .child(text_field(
                        "appr-reply-input",
                        "输入你的答复…",
                        true,
                        move || {
                            store.read(|app| {
                                app.approval_reply_drafts
                                    .get(&id_val)
                                    .cloned()
                                    .unwrap_or_default()
                            })
                        },
                        move |v| store.set_approval_reply_draft(id_chg.clone(), v.to_owned()),
                    ))
                    .child(action_button(
                        "appr-reply-btn",
                        "发送回复",
                        true,
                        move || {
                            is_busy.get()
                                || !is_pending.get()
                                || store.read(|app| {
                                    app.approval_reply_drafts
                                        .get(&id_dis)
                                        .is_none_or(|s| s.trim().is_empty())
                                })
                        },
                        move || {
                            let (ver, reply_text) = store.read_untracked(|app| {
                                (
                                    app.approval_rendered_version(&id_btn),
                                    app.approval_reply_drafts
                                        .get(&id_btn)
                                        .cloned()
                                        .unwrap_or_default(),
                                )
                            });
                            store.decide_approval_at_version(
                                id_btn.clone(),
                                Decision::Reply { text: reply_text },
                                ver,
                            );
                        },
                    ))
            },
        ))
        .child(when(
            move || matches!(kind.get(), Some(ApprovalKind::Review)),
            move || {
                let id_rev = aid_review.clone();
                let id_ack = aid_review.clone();
                view()
                    .gap_3()
                    .child(
                        text(move || {
                            store.read(|app| {
                                let Some(rev_id) = app
                                    .session
                                    .store
                                    .approvals
                                    .get(&id_rev)
                                    .and_then(|a| a.review_id.as_ref())
                                else {
                                    return SharedString::default();
                                };
                                let Some(rev) = app.session.store.reviews.get(rev_id) else {
                                    return SharedString::default();
                                };
                                let range = format!(
                                    "{} ({}..{})",
                                    rev.range.repo,
                                    rev.range.base.as_deref().unwrap_or("?"),
                                    rev.range.head.as_deref().unwrap_or("HEAD")
                                );
                                let findings = rev.findings.as_deref().unwrap_or("无问题");
                                SharedString::from(format!(
                                    "结论：{} · {range}\n{findings}",
                                    format_review_verdict(rev.verdict)
                                ))
                            })
                        })
                        .test_id("review-findings-text")
                        .text_sm()
                        .text_color(ui::fg),
                    )
                    .child(action_button(
                        "appr-ack-btn",
                        "知道了",
                        true,
                        move || is_busy.get() || !is_pending.get(),
                        move || {
                            let ver =
                                store.read_untracked(|app| app.approval_rendered_version(&id_ack));
                            store.decide_approval_at_version(id_ack.clone(), Decision::Ack, ver)
                        },
                    ))
            },
        ))
}

/// Compact summary card for an outbox waiting item that delegates full editing/preflight/history
/// to the canonical `InspectorState::Outbox` panel while keeping 1-click retry/discard triage.
fn outbox_waiting_detail(store: AppStore, outbox_id: OutboxId) -> impl IntoElement {
    let ob_info = outbox_id.clone();
    let ob_title = outbox_id.clone();
    let status = computed(move || {
        store.read(|app| app.session.store.outbox.get(&ob_title).map(|ob| ob.status))
    });
    let ob_dis = outbox_id.clone();
    let ob_discard = outbox_id.clone();
    let ob_discard_dis = outbox_id.clone();
    let ob_inspect = outbox_id.clone();
    let ob_retry = outbox_id;

    view()
        .p_5()
        .gap_3()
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
                .child(
                    text(move || match status.get() {
                        Some(OutboxStatus::Unknown) => "可能已发出，请先核实对方是否收到",
                        Some(OutboxStatus::AwaitingAuth) => "授权已过期",
                        Some(OutboxStatus::Failed) => "发送失败",
                        _ => "外发待核对",
                    })
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    .text_color(ui::fg),
                )
                .child(action_button(
                    "waiting-open-outbox-inspector-btn",
                    "在活页核对并编辑 →",
                    true,
                    || false,
                    move || store.open_outbox_inspector(ob_inspect.clone()),
                )),
        )
        .child(
            text(move || {
                store.read(|app| {
                    let Some(ob) = app.session.store.outbox.get(&ob_info) else {
                        return SharedString::default();
                    };
                    let mut lines = vec![ob.target.display.as_str()];
                    if let Some(error) = &ob.error {
                        lines.push(&error.reason);
                    }
                    lines.push(&ob.text);
                    SharedString::from(lines.join("\n\n"))
                })
            })
            .text_base()
            .text_color(ui::fg),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(action_button(
                    "waiting-retry-outbox-btn",
                    move || match status.get() {
                        Some(OutboxStatus::Unknown) => "重试发送（可能重复）",
                        Some(OutboxStatus::AwaitingAuth) => "重新授权后重试",
                        _ => "重试发送",
                    },
                    false,
                    move || !store.read(|app| app.can_retry_outbox(&ob_dis)),
                    move || store.retry_outbox(ob_retry.clone()),
                ))
                .child(danger_button(
                    "waiting-discard-outbox-btn",
                    "删除待发",
                    move || !store.read(|app| app.can_discard_outbox(&ob_discard_dis)),
                    move || store.discard_outbox(ob_discard.clone()),
                )),
        )
}

/// Renders the global `等你 N` operational inbox with filters and interactive cards.
pub(crate) fn waiting_view(store: AppStore) -> impl IntoElement {
    let filter = computed(move || store.read(|app| app.waiting_filter));
    let items = computed(move || store.read(|app| app.filtered_waiting()));
    let selected = computed(move || store.read(|app| app.selected_waiting()));

    // Keyboard continuous triage (DESIGN §触6.1): active only while no text field or overlay has focus.
    let triage_allowed = move || {
        !store.quick_note_open.get_untracked()
            && store.read_untracked(|app| {
                !app.command_palette_open
                    && !app.shortcuts_sheet_open
                    && !app.seat_modal_open
                    && !app.create_project_modal.open
            })
    };
    for (key, delta) in [("j", 1_isize), ("down", 1), ("k", -1), ("up", -1)] {
        on_key_with(
            key,
            KeyOptions {
                when: When::NotEditing,
                repeat: true,
                ..Default::default()
            },
            move |_| {
                if triage_allowed() {
                    store.step_waiting_selection(delta);
                }
            },
        );
    }
    on_key_with(
        "a",
        KeyOptions {
            when: When::NotEditing,
            ..Default::default()
        },
        move |_| {
            if triage_allowed() {
                store.keyboard_approve_selected_waiting();
            }
        },
    );
    on_key_with(
        "r",
        KeyOptions {
            when: When::NotEditing,
            ..Default::default()
        },
        move |_| {
            if triage_allowed() {
                store.focus_waiting_reject_input();
            }
        },
    );

    view()
        .flex_1()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .px_5()
                .py_3()
                .gap_3()
                .border_b_1()
                .border_color(ui::border_color)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .child(
                            text(move || {
                                SharedString::from(format!(
                                    "等你 {}",
                                    store.read(|app| app.waiting_count())
                                ))
                            })
                            .test_id("route-title")
                            .text_xl()
                            .font_weight(FontWeight::BOLD)
                            .text_color(ui::fg),
                        )
                        .child(
                            text("J/K 切卡 · A 批准 · R 填拒绝理由")
                                .test_id("waiting-keyboard-hint")
                                .text_xs()
                                .text_color(ui::muted_fg),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .gap_2()
                        .child(tab_button(
                            WaitingFilter::All.test_id(),
                            WaitingFilter::All.label(),
                            move || filter.get() == WaitingFilter::All,
                            move || store.set_waiting_filter(WaitingFilter::All),
                        ))
                        .child(tab_button(
                            WaitingFilter::ApprovalsAndOutbox.test_id(),
                            WaitingFilter::ApprovalsAndOutbox.label(),
                            move || filter.get() == WaitingFilter::ApprovalsAndOutbox,
                            move || store.set_waiting_filter(WaitingFilter::ApprovalsAndOutbox),
                        ))
                        .child(tab_button(
                            WaitingFilter::AsksAndGlances.test_id(),
                            WaitingFilter::AsksAndGlances.label(),
                            move || filter.get() == WaitingFilter::AsksAndGlances,
                            move || store.set_waiting_filter(WaitingFilter::AsksAndGlances),
                        ))
                        .child(tab_button(
                            WaitingFilter::ReviewsAndDeliveries.test_id(),
                            WaitingFilter::ReviewsAndDeliveries.label(),
                            move || filter.get() == WaitingFilter::ReviewsAndDeliveries,
                            move || store.set_waiting_filter(WaitingFilter::ReviewsAndDeliveries),
                        ))
                        .child(tab_button(
                            WaitingFilter::SeatAndTasks.test_id(),
                            WaitingFilter::SeatAndTasks.label(),
                            move || filter.get() == WaitingFilter::SeatAndTasks,
                            move || store.set_waiting_filter(WaitingFilter::SeatAndTasks),
                        )),
                ),
        )
        .child(when(
            move || store.read(|app| app.notice.is_some()),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .py_1p5()
                    .bg(ui::card_bg)
                    .border_b_1()
                    .border_color(ui::border_color)
                    .child(
                        text(move || {
                            store.read(|app| {
                                SharedString::from(app.notice.clone().unwrap_or_default())
                            })
                        })
                        .test_id("waiting-notice")
                        .flex_1()
                        .min_w(px(0.0))
                        .text_xs()
                        .text_color(ui::muted_fg),
                    )
                    .child(icon_button(
                        "waiting-notice-dismiss",
                        Icon::Close,
                        "关闭提示",
                        || false,
                        || false,
                        move || store.dismiss_notice(),
                    ))
            },
        ))
        .child(
            view()
                .flex_1()
                .flex_row()
                .min_w(px(0.0))
                .child(
                    view()
                        .w(px(340.0))
                        .border_r_1()
                        .border_color(ui::border_color)
                        .bg(ui::card_bg)
                        .p_3()
                        .gap_1()
                        .child(when(
                            move || {
                                store.read(|app| {
                                    app.rule_candidates.iter().any(|item| !item.accepted)
                                })
                            },
                            move || {
                                sidebar_row(
                                    "waiting-rule-candidates",
                                    "每日复盘 · 规则候选",
                                    "查看纠正出处，决定哪些写入长期规则",
                                    || false,
                                    move || {
                                        store.open_settings(crate::store::SOUL_SETTINGS_SECTION)
                                    },
                                )
                            },
                        ))
                        .child(when(
                            move || items.with(|list| list.is_empty()),
                            || empty_state("当前分类无待处理事项"),
                        ))
                        .child(scroll().flex_1().child(view().gap_1().child(each(
                            items,
                            |w: &WaitingView| w.id.clone(),
                            move |w, _| {
                                let id = w.get_untracked().id;
                                let id_sel = id.clone();
                                let id_press = id.clone();
                                let test_id = format!("waiting-item-{}", id.replace(':', "-"));
                                sidebar_row(
                                    &test_id,
                                    move || w.with(|x| SharedString::from(x.title.clone())),
                                    move || {
                                        w.with(|x| SharedString::from(store.read(|app| app.waiting_label(x))))
                                    },
                                    move || {
                                        selected.with(|sel| {
                                            sel.as_ref().is_some_and(|x| x.id == id_sel)
                                        })
                                    },
                                    move || store.select_waiting_item(id_press.clone()),
                                )
                            },
                        )))),
                )
                .child(
                    scroll()
                        .flex_1()
                        .child(view().p_5().child(match_selected_waiting(store, selected))),
                ),
        )
}

fn match_selected_waiting(
    store: AppStore,
    selected: Memo<Option<WaitingView>>,
) -> impl IntoElement {
    let target_key = computed(move || {
        selected.with(|sel| sel.as_ref().map(|w| (w.target.entity, w.target.id.clone())))
    });

    view()
        .flex_1()
        .child(when(
            move || target_key.with(Option::is_none),
            || empty_state("全部处理完成"),
        ))
        .child(when(
            move || target_key.with(|t| matches!(t, Some((EntityKind::Approval, _)))),
            move || {
                let single = computed(move || {
                    target_key
                        .get()
                        .and_then(|(k, id)| (k == EntityKind::Approval).then_some(ApprovalId(id)))
                        .into_iter()
                        .collect::<Vec<_>>()
                });
                each(
                    single,
                    |id: &ApprovalId| id.0.clone(),
                    move |id_sig, _| {
                        let id = id_sig.get_untracked();
                        view()
                            .gap_3()
                            .child(approval_detail_card(store, id.clone()))
                            .child(snooze_row(store, id, SnoozeHost::Waiting))
                    },
                )
            },
        ))
        .child(when(
            move || target_key.with(|t| matches!(t, Some((EntityKind::Outbox, _)))),
            move || {
                let single = computed(move || {
                    target_key
                        .get()
                        .and_then(|(k, id)| (k == EntityKind::Outbox).then_some(OutboxId(id)))
                        .into_iter()
                        .collect::<Vec<_>>()
                });
                each(
                    single,
                    |id: &OutboxId| id.0.clone(),
                    move |id_sig, _| outbox_waiting_detail(store, id_sig.get_untracked()),
                )
            },
        ))
        .child(when(
            move || target_key.with(|t| matches!(t, Some((EntityKind::Waiting, id)) if id.starts_with("event:"))),
            move || {
                let item = computed(move || {
                    store.read(|app| {
                        let id = app.selected_waiting_id.as_deref()?;
                        app.session.store.waiting.get(id).cloned()
                    })
                });
                view()
                    .p_5()
                    .gap_4()
                    .rounded(ui::radius)
                    .border_1()
                    .border_color(ui::border_color)
                    .bg(ui::card_bg)
                    .child(
                        text(move || {
                            item.with(|w| {
                                SharedString::from(
                                    w.as_ref().map(|x| x.title.clone()).unwrap_or_default(),
                                )
                            })
                        })
                        .text_lg()
                        .font_weight(FontWeight::BOLD)
                        .text_color(ui::fg),
                    )
                    .child(
                        text(move || {
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as i64)
                                .unwrap_or(0);
                            item.with(|w| {
                                let Some(w) = w else {
                                    return SharedString::default();
                                };
                                let mut lines = Vec::new();
                                if let Some(due) = w.due_at {
                                    lines.push(format!(
                                        "截止：{}",
                                        format_deadline_countdown(due, now, w.silent_consent)
                                    ));
                                }
                                if let Some(detail) = &w.detail {
                                    lines.push(detail.clone());
                                }
                                if let Some(proj) = &w.suggested_project
                                    && w.project_id.is_none()
                                {
                                    lines.push(format!("建议建项：{proj}"));
                                }
                                SharedString::from(lines.join("\n"))
                            })
                        })
                        .text_sm()
                        .text_color(ui::muted_fg),
                    )
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .gap_2()
                            .child(when(
                                move || item.with(|w| w.as_ref().and_then(|x| x.lane.as_ref()).is_some()),
                                move || {
                                    action_button(
                                        "waiting-mail-open-prep-btn",
                                        "打开后台预研线程 →",
                                        true,
                                        || false,
                                        move || {
                                            if let Some(lane) =
                                                item.get_untracked().and_then(|w| w.lane)
                                            {
                                                store.select_thread(lane);
                                            }
                                        },
                                    )
                                },
                            ))
                            .child(when(
                                move || {
                                    item.with(|w| {
                                        w.as_ref().is_some_and(|x| {
                                            x.kind == WaitingKind::MailDeadline
                                                && x.project_id.is_none()
                                                && x.suggested_project.is_some()
                                        })
                                    })
                                },
                                move || {
                                    action_button(
                                        "waiting-mail-promote-project-btn",
                                        "一键创建项目",
                                        false,
                                        || false,
                                        move || {
                                            if let Some(w) = item.get_untracked()
                                                && let (Some(eid), Some(name)) = (
                                                    w.id.strip_prefix("event:")
                                                        .and_then(|s| s.parse::<i64>().ok()),
                                                    w.suggested_project,
                                                )
                                            {
                                                store.promote_event_project(eid, name, None);
                                            }
                                        },
                                    )
                                },
                            ))
                            .child(action_button(
                                "waiting-mail-done-btn",
                                "标记已处理",
                                false,
                                || false,
                                move || {
                                    if let Some(eid) = item
                                        .get_untracked()
                                        .and_then(|w| w.id.strip_prefix("event:").and_then(|s| s.parse::<i64>().ok()))
                                    {
                                        store.resolve_mail_event(eid, "done");
                                    }
                                },
                            ))
                            .child(action_button(
                                "waiting-mail-drop-btn",
                                "无需我回 / 忽略",
                                false,
                                || false,
                                move || {
                                    if let Some(eid) = item
                                        .get_untracked()
                                        .and_then(|w| w.id.strip_prefix("event:").and_then(|s| s.parse::<i64>().ok()))
                                    {
                                        store.resolve_mail_event(eid, "dropped");
                                    }
                                },
                            )),
                    )
            },
        ))
        .child(when(
            move || target_key.with(|t| matches!(t, Some((EntityKind::Seat, _)))),
            move || {
                view().gap_3().child(action_button(
                    "waiting-open-seat-btn",
                    "查看席位详情",
                    true,
                    || false,
                    move || store.open_seat(),
                ))
            },
        ))
}

/// Compact strip rendered inside a thread when that thread owns pending approval/ask cards.
pub(crate) fn thread_inline_waiting_strip(store: AppStore) -> impl IntoElement {
    let pending = computed(move || {
        store.read(|app| {
            app.pending_approvals_for_lane(&app.active_lane)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    when(
        move || pending.with(|list| !list.is_empty()),
        move || {
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap_2()
                .px_4()
                .py_2()
                .bg(ui::card_bg)
                .border_b_1()
                .border_color(ui::border_color)
                .child(each(
                    pending,
                    |a: &ApprovalView| a.id.0.clone(),
                    move |appr, _| {
                        let aid = appr.get_untracked().id;
                        let outbox_id = appr.get_untracked().outbox_id;
                        let btn_id = format!("inline-appr-{}", aid.0);
                        let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .style_when(is_mobile, |s| s.w_full().min_w(px(0.0)).justify_between())
                            .child(
                                view()
                                    .style_when(is_mobile, |s| s.flex_1().min_w(px(0.0)))
                                    .child(pill_badge(
                                        move || {
                                            appr.with(|a| {
                                                SharedString::from(format!("待处理：{}", a.title))
                                            })
                                        },
                                        true,
                                    )),
                            )
                            .child(
                                view().flex_shrink_0().child(action_button(
                                    &btn_id,
                                    "处理",
                                    false,
                                    || false,
                                    move || {
                                        if let Some(ob_id) = outbox_id.clone() {
                                            store.open_outbox_inspector(ob_id);
                                        } else {
                                            store.open_approval_inspector(aid.clone());
                                        }
                                    },
                                )),
                            )
                    },
                ))
        },
    )
}
