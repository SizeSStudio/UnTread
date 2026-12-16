//! On-demand right-hand contextual `活页` (Inspector) pane (12 §5.1, D26).
//!
//! Six modes sharing a quiet hairline frame with `½` (55%) / `⅔` (70%) width presets and close:
//! 1. `InspectorState::Outbox(outbox_id)` — letter-sheet draft editor, Feishu structured card
//!    preview, inline AI draft revision, live sha256 lock, and sticky bottom one-click send bar.
//! 2. `InspectorState::Approval(approval_id)` — approval / ask / glance / review cards with full
//!    optimistic-lock conflict & stale-banner protection.
//! 3. `InspectorState::ThreadArtifact(tab)` — native sandboxed `<WebView>` HTML preview (with
//!    system browser fallback), Split/Unified `DiffView`, and Progress record.
//! 4. `InspectorState::Event(event)` — read-only evidence card for a timeline / unassigned event
//!    (quote, source, jump to thread / outbox, follow up in a new thread).
//! 5. `InspectorState::KbHit(hit)` — read-only quote card for a `⌘K` `ut-kb` search hit.
//! 6. `InspectorState::ProjectView { .. }` — a project's declared `html_file` page (directory-jailed
//!    `ut-artifact://` WebView) or `loopback_app` (plain loopback-only WebView, health-gated), with
//!    an extra `全宽` width preset.

use nsh_core::prelude::*;
use ut_client::app_state::{
    DesktopAppState, INSPECTOR_MIN_WIDTH, InspectorState, InspectorWidthPreset, ThreadArtifactTab,
    agent_spec_label, civil_from_days, clamp_inspector_width, event_distinct_summary,
    event_headline, format_channel, format_clock, format_event_category, format_event_source,
    format_identity, format_kb_engine, format_kb_freshness, format_kb_updated_at,
    format_outbox_status, format_role_binding, format_thread_status, local_day,
    outbox_mentions_attachment,
};
use ut_client::diff_parser::ParsedFileDiff;
use ut_client::workbench::DiffViewMode;
use ut_protocol::api::types::{ActionId, ApprovalId, LaneId, OutboxId, ProjectId};
use ut_protocol::api::views::{
    ChannelKind, FeishuCardAction, FeishuCardField, FeishuCardSpec, Identity, KbHitView,
    OutboxRevisionView, OutboxStatus, OutboxView, PreflightCheck, ProgressView,
    ProjectEventCategory, ProjectEventView, ProjectView, ProjectViewKind, ThreadStatus,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        MenuOption, action_button, chip_button, danger_button, empty_state, icon_button,
        ime_input_field, menu_select, pill_badge, quiet_button, section_label, status_dot,
        tab_button, text_field,
    },
    diff::code_diff_view,
    icons::Icon,
    markdown::streaming_markdown_view,
    webview::html_artifact_webview_for_path,
};
use crate::views::files::files_tab_body;
use crate::views::waiting::{SnoozeHost, approval_detail_card, snooze_row};

// ---------------------------------------------------------------- Mode 1: Outbox letter inspector

fn feishu_card_preview(
    card_sig: Memo<Option<FeishuCardSpec>>,
    body_text: impl Fn() -> String + Copy + 'static,
) -> impl IntoElement {
    let fields = computed(move || {
        card_sig.with(|c| {
            c.as_ref()
                .map(|x| x.fields.iter().cloned().enumerate().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let actions = computed(move || {
        card_sig.with(|c| {
            c.as_ref()
                .map(|x| x.actions.iter().cloned().enumerate().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });

    when(
        move || card_sig.with(Option::is_some),
        move || {
            view()
                .test_id("feishu-card-preview")
                .gap_2()
                .child(
                    text("飞书卡片预览 · 收件人看到的样子")
                        .text_xs()
                        .text_color(ui::muted_fg),
                )
                .child(
                    view()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::surface_bg)
                        .overflow_hidden()
                        // Card header band
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .px_3()
                                .py_2p5()
                                .bg(ui::card_bg)
                                .border_b_1()
                                .border_color(ui::border_color)
                                .child(
                                    text(move || {
                                        card_sig.with(|c| {
                                            SharedString::from(
                                                c.as_ref()
                                                    .map(|x| x.header.clone())
                                                    .unwrap_or_default(),
                                            )
                                        })
                                    })
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::fg),
                                )
                                .child(when(
                                    move || {
                                        card_sig.with(|c| {
                                            c.as_ref()
                                                .and_then(|x| x.tag.as_deref())
                                                .is_some_and(|t| !t.is_empty())
                                        })
                                    },
                                    move || {
                                        pill_badge(
                                            move || {
                                                card_sig.with(|c| {
                                                    SharedString::from(
                                                        c.as_ref()
                                                            .and_then(|x| x.tag.clone())
                                                            .unwrap_or_default(),
                                                    )
                                                })
                                            },
                                            false,
                                        )
                                    },
                                )),
                        )
                        // Card body: two-column key/value fields + markdown + action buttons + note
                        .child(
                            view()
                                .p_3()
                                .gap_3()
                                .child(when(
                                    move || fields.with(|f| !f.is_empty()),
                                    move || {
                                        view().flex_row().flex_wrap().gap_3().child(each(
                                            fields,
                                            |(idx, _): &(usize, FeishuCardField)| *idx,
                                            |f_sig, _| {
                                                view()
                                                    .min_w(px(140.0))
                                                    .gap_0p5()
                                                    .child(
                                                        text(move || {
                                                            f_sig.with(|(_, f)| {
                                                                SharedString::from(f.label.clone())
                                                            })
                                                        })
                                                        .text_xs()
                                                        .text_color(ui::muted_fg),
                                                    )
                                                    .child(
                                                        text(move || {
                                                            f_sig.with(|(_, f)| {
                                                                SharedString::from(f.value.clone())
                                                            })
                                                        })
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(ui::fg),
                                                    )
                                            },
                                        ))
                                    },
                                ))
                                .child(streaming_markdown_view(body_text, || false))
                                .child(when(
                                    move || actions.with(|a| !a.is_empty()),
                                    move || {
                                        view()
                                            .pt_2()
                                            .border_t_1()
                                            .border_color(ui::border_color)
                                            .flex_row()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(each(
                                                actions,
                                                |(idx, _): &(usize, FeishuCardAction)| *idx,
                                                |a_sig, _| {
                                                    let is_primary =
                                                        a_sig.get_untracked().1.primary;
                                                    pill_badge(
                                                        move || {
                                                            a_sig.with(|(_, a)| {
                                                                SharedString::from(a.label.clone())
                                                            })
                                                        },
                                                        is_primary,
                                                    )
                                                },
                                            ))
                                    },
                                ))
                                .child(when(
                                    move || {
                                        card_sig.with(|c| {
                                            c.as_ref()
                                                .and_then(|x| x.note.as_deref())
                                                .is_some_and(|n| !n.is_empty())
                                        })
                                    },
                                    move || {
                                        text(move || {
                                            card_sig.with(|c| {
                                                SharedString::from(
                                                    c.as_ref()
                                                        .and_then(|x| x.note.clone())
                                                        .unwrap_or_default(),
                                                )
                                            })
                                        })
                                        .text_xs()
                                        .text_color(ui::muted_fg)
                                    },
                                )),
                        ),
                )
        },
    )
}

fn outbox_inspector_body(store: AppStore, outbox_id: OutboxId) -> impl IntoElement {
    let id_memo = outbox_id.clone();
    let ob_memo =
        computed(move || store.read(|app| app.session.store.outbox.get(&id_memo).cloned()));

    let id_stale = outbox_id.clone();
    let id_dirty = outbox_id.clone();
    let id_ai_pending = outbox_id.clone();
    let id_ai_val = outbox_id.clone();
    let id_ai_chg = outbox_id.clone();
    let id_ai_submit = outbox_id.clone();
    let id_ai_btn = outbox_id.clone();
    let id_chip_short = outbox_id.clone();
    let id_chip_soft = outbox_id.clone();
    let id_chip_deadline = outbox_id.clone();
    let id_draft_val = outbox_id.clone();
    let id_draft_chg = outbox_id.clone();
    let id_card_body = outbox_id.clone();
    let id_sync = outbox_id.clone();
    let id_save = outbox_id.clone();
    let id_pf = outbox_id.clone();
    let id_send = outbox_id.clone();
    let id_reject = outbox_id.clone();
    let id_retry = outbox_id.clone();
    let id_retry_dis = outbox_id.clone();
    let id_offline = outbox_id.clone();
    let id_inflight = outbox_id.clone();
    let id_failed = outbox_id.clone();
    let id_revisions = outbox_id.clone();

    let is_stale = computed(move || store.read(|app| app.outbox_is_stale(&id_stale)));
    let has_unsaved = computed(move || store.read(|app| app.outbox_has_unsaved_edits(&id_dirty)));
    let ai_pending =
        computed(move || store.read(|app| app.outbox_ai_pending.contains(&id_ai_pending)));
    let is_queued_offline = computed(move || {
        store.read(|app| {
            app.is_outbox_retry_queued_offline(&id_offline)
                || app
                    .session
                    .store
                    .outbox
                    .get(&id_offline)
                    .and_then(|o| o.approval_id.as_ref())
                    .is_some_and(|aid| app.is_approval_queued_offline(aid))
        })
    });
    let is_in_flight = computed(move || {
        store.read(|app| {
            app.is_outbox_retry_in_flight(&id_inflight)
                || app
                    .session
                    .store
                    .outbox
                    .get(&id_inflight)
                    .and_then(|o| o.approval_id.as_ref())
                    .is_some_and(|aid| app.is_approval_in_flight(aid))
        })
    });
    let failed_write =
        computed(move || store.read(|app| app.failed_or_unknown_write_for_outbox(&id_failed)));

    let feishu_card = computed(move || {
        ob_memo.with(|opt| {
            let ob = opt.as_ref()?;
            if matches!(ob.channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm) {
                ob.meta.feishu_card.clone()
            } else {
                None
            }
        })
    });
    let checks = computed(move || {
        ob_memo.with(|opt| {
            opt.as_ref()
                .and_then(|o| o.preflight.as_ref())
                .map(|p| p.checks.clone())
                .unwrap_or_default()
        })
    });
    let hunk_id = outbox_id.clone();
    let hunk_count = computed(move || store.read(|app| app.remaining_ai_hunks(&hunk_id)));
    let is_editable = move || {
        ob_memo.with(|opt| {
            opt.as_ref().is_some_and(|o| {
                matches!(
                    o.status,
                    OutboxStatus::QueuedUnsent | OutboxStatus::Approved | OutboxStatus::Failed
                )
            })
        })
    };
    let supports_ai = move || {
        ob_memo.with(|opt| {
            opt.as_ref().is_some_and(|o| {
                !matches!(
                    o.status,
                    OutboxStatus::Sending
                        | OutboxStatus::Sent
                        | OutboxStatus::Rejected
                        | OutboxStatus::Unknown
                        | OutboxStatus::Invalidated
                )
            })
        })
    };
    let is_pending_send = move || {
        ob_memo.with(|opt| {
            opt.as_ref()
                .is_some_and(|o| o.status == OutboxStatus::QueuedUnsent && o.approval_id.is_some())
        })
    };
    let is_busy = computed(move || {
        ob_memo.with(|opt| {
            let Some(o) = opt else { return false };
            let Some(aid) = o.approval_id.as_ref() else {
                return false;
            };
            store.read(|app| app.is_one_click_send_busy(&o.id, aid))
        })
    });
    let is_retryable = move || {
        ob_memo.with(|opt| {
            opt.as_ref()
                .is_some_and(|o| ut_protocol::api::policy::outbox_retryable(o.status))
        })
    };
    let can_discard = move || {
        ob_memo.with(|opt| {
            opt.as_ref().is_some_and(|o| {
                !matches!(
                    o.status,
                    OutboxStatus::Sent | OutboxStatus::Sending | OutboxStatus::Rejected
                )
            })
        })
    };
    let is_unknown = move || {
        ob_memo.with(|opt| {
            opt.as_ref()
                .is_some_and(|o| o.status == OutboxStatus::Unknown)
        })
    };

    view()
        .flex_1()
        .min_h(px(0.0))
        .child(when(
            move || ob_memo.with(Option::is_none),
            || empty_state("找不到该发件箱草稿"),
        ))
        .child(when(
            move || ob_memo.with(Option::is_some),
            move || {
                let id_card = id_card_body.clone();
                let card_body_memo =
                    computed(move || store.read(|app| app.outbox_draft_text(&id_card)));
                let id_draft_val = id_draft_val.clone();
                let id_sim = outbox_id.clone();
                let id_save_retry = outbox_id.clone();
                let id_draft_chg = id_draft_chg.clone();
                let id_sync = id_sync.clone();
                let id_ai_val = id_ai_val.clone();
                let id_ai_chg = id_ai_chg.clone();
                let id_ai_submit = id_ai_submit.clone();
                let id_ai_btn = id_ai_btn.clone();
                let id_chip_short = id_chip_short.clone();
                let id_chip_soft = id_chip_soft.clone();
                let id_chip_deadline = id_chip_deadline.clone();
                let id_send = id_send.clone();
                let id_save = id_save.clone();
                let id_pf = id_pf.clone();
                let id_reject = id_reject.clone();
                let id_retry = id_retry.clone();
                let id_retry_dis = id_retry_dis.clone();
                let id_revisions = id_revisions.clone();

                view()
                    .flex_1()
                    .min_h(px(0.0))
                    // Scrollable letter content
                    .child(
                        scroll().flex_1().child(
                            view()
                                .p_4()
                                .gap_4()
                                // Identity, channel, target, status, version
                                .child(
                                    view()
                                        .gap_1p5()
                                        .pb_3()
                                        .border_b_1()
                                        .border_color(ui::border_color)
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
                                                        .gap_1p5()
                                                        .child(status_dot(move || {
                                                            ob_memo.with(|opt| match opt {
                                                                Some(o)
                                                                    if o.status
                                                                        == OutboxStatus::Sent =>
                                                                {
                                                                    ui::status_online_color()
                                                                }
                                                                Some(o)
                                                                    if matches!(
                                                                        o.status,
                                                                        OutboxStatus::Failed
                                                                            | OutboxStatus::Unknown
                                                                            | OutboxStatus::Rejected
                                                                    ) =>
                                                                {
                                                                    ui::status_danger_color()
                                                                }
                                                                Some(o)
                                                                    if o.identity
                                                                        == Identity::Owner =>
                                                                {
                                                                    ui::status_pending_color()
                                                                }
                                                                _ => ui::muted_fg(),
                                                            })
                                                        }))
                                                        .child(
                                                            text(move || {
                                                                ob_memo.with(|opt| {
                                                                    let Some(o) = opt else {
                                                                        return SharedString::default();
                                                                    };
                                                                    SharedString::from(format!(
                                                                        "{} · {} · {}",
                                                                        format_identity(o.identity),
                                                                        format_channel(o.channel),
                                                                        format_outbox_status(
                                                                            o.status
                                                                        )
                                                                    ))
                                                                })
                                                            })
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(ui::fg),
                                                        ),
                                                )
                                                .child(
                                                    text(move || {
                                                        ob_memo.with(|opt| {
                                                            opt.as_ref()
                                                                .map(|o| {
                                                                    SharedString::from(format!(
                                                                        "v{}",
                                                                        o.draft_version
                                                                    ))
                                                                })
                                                                .unwrap_or_default()
                                                        })
                                                    })
                                                    .test_id("inspector-outbox-version")
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ui::muted_fg),
                                                ),
                                        )
                                        .child(
                                            text(move || {
                                                ob_memo.with(|opt| {
                                                    let Some(o) = opt else {
                                                        return SharedString::default();
                                                    };
                                                    match o.meta.subject.as_deref() {
                                                        Some(subj) if !subj.is_empty() => {
                                                            SharedString::from(format!(
                                                                "致 {} · {subj}",
                                                                o.target.display
                                                            ))
                                                        }
                                                        _ => SharedString::from(format!(
                                                            "致 {}",
                                                            o.target.display
                                                        )),
                                                    }
                                                })
                                            })
                                            .text_base()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ui::fg),
                                        )
                                        .child(
                                            view()
                                                .flex_row()
                                                .flex_wrap()
                                                .gap_1p5()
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
                                                                    failed_write.with(|fw| match fw
                                                                    {
                                                                        Some((_, true, _)) => {
                                                                            SharedString::from(
                                                                                "结果不明",
                                                                            )
                                                                        }
                                                                        Some((_, false, _)) => {
                                                                            SharedString::from(
                                                                                "操作失败",
                                                                            )
                                                                        }
                                                                        None => {
                                                                            SharedString::default()
                                                                        }
                                                                    })
                                                                },
                                                                true,
                                                            ))
                                                            .child(quiet_button(
                                                                "inspector-dismiss-failed-btn",
                                                                "清除提示",
                                                                || false,
                                                                || false,
                                                                move || {
                                                                    if let Some((op_id, _, _)) =
                                                                        failed_write.get_untracked()
                                                                    {
                                                                        store.dismiss_failed_write(
                                                                            op_id,
                                                                        );
                                                                    }
                                                                },
                                                            ))
                                                    },
                                                )),
                                        ),
                                )
                                // Stale draft notice
                                .child(when(
                                    move || is_stale.get(),
                                    move || {
                                        let isync = id_sync.clone();
                                        view()
                                            .p_3()
                                            .gap_2()
                                            .rounded(ui::radius)
                                            .border_1()
                                            .border_color(ui::status_pending_color)
                                            .bg(ui::status_pending_soft)
                                            .child(
                                                text("草稿已被外部更新，请先加载最新版核对后再发出")
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(ui::fg),
                                            )
                                            .child(action_button(
                                                "inspector-outbox-sync-btn",
                                                "同步最新版",
                                                true,
                                                || false,
                                                move || store.sync_outbox_to_latest(isync.clone()),
                                            ))
                                    },
                                ))
                                // Unknown delivery warning
                                .child(when(
                                    is_unknown,
                                    || {
                                        view()
                                            .p_3()
                                            .rounded(ui::radius)
                                            .border_1()
                                            .border_color(ui::status_danger_color)
                                            .bg(ui::status_danger_soft)
                                            .child(
                                                text("可能已发出：发件结果不明，重试前请先核实对方是否已收到")
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(ui::status_danger_color),
                                            )
                                    },
                                ))
                                // Delivery error note
                                .child(when(
                                    move || {
                                        ob_memo.with(|opt| {
                                            opt.as_ref().is_some_and(|o| o.error.is_some())
                                        })
                                    },
                                    move || {
                                        text(move || {
                                            ob_memo.with(|opt| {
                                                opt.as_ref()
                                                    .and_then(|o| o.error.as_ref())
                                                    .map(|e| {
                                                        SharedString::from(format!(
                                                            "错误：{}",
                                                            e.reason
                                                        ))
                                                    })
                                                    .unwrap_or_default()
                                            })
                                        })
                                        .text_xs()
                                        .text_color(ui::status_danger_color)
                                    },
                                ))
                                // Feishu structured card preview (Feishu channels only)
                                .child(feishu_card_preview(feishu_card, move || {
                                    card_body_memo.get()
                                }))
                                // Body editor + live sha256 hash
                                .child(
                                    view()
                                        .gap_2()
                                        .child(when(is_editable, move || {
                                            let iv = id_draft_val.clone();
                                            let ic = id_draft_chg.clone();
                                            text_field(
                                                "inspector-outbox-editor",
                                                "编辑外发正文…",
                                                true,
                                                move || store.read(|app| app.outbox_draft_text(&iv)),
                                                move |v| {
                                                    store.set_outbox_draft(ic.clone(), v.to_owned())
                                                },
                                            )
                                        }))
                                        .child(when(
                                            move || !is_editable(),
                                            move || {
                                                view()
                                                    .p_3()
                                                    .rounded(ui::radius)
                                                    .border_1()
                                                    .border_color(ui::border_color)
                                                    .bg(ui::card_bg)
                                                    .child(
                                                        text(move || {
                                                            ob_memo.with(|opt| {
                                                                SharedString::from(
                                                                    opt.as_ref()
                                                                        .map(|o| o.text.clone())
                                                                        .unwrap_or_default(),
                                                                )
                                                            })
                                                        })
                                                        .text_sm()
                                                        .text_color(ui::fg),
                                                    )
                                            },
                                        ))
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
                                                        .child(status_dot(move || {
                                                            ob_memo.with(|opt| {
                                                                let ok = opt.as_ref().is_some_and(
                                                                    |o| {
                                                                        o.preflight
                                                                            .as_ref()
                                                                            .is_some_and(|p| {
                                                                                p.ok
                                                                                    && p.content_hash
                                                                                        == o.content_hash
                                                                            })
                                                                    },
                                                                );
                                                                if ok {
                                                                    ui::status_online_color()
                                                                } else {
                                                                    ui::muted_fg()
                                                                }
                                                            })
                                                        }))
                                                        .child(
                                                            text(move || {
                                                                ob_memo.with(|opt| {
                                                                    let Some(o) = opt else {
                                                                        return SharedString::default();
                                                                    };
                                                                    let short: String =
                                                                        o.content_hash.chars().take(12).collect();
                                                                    SharedString::from(format!(
                                                                        "校验码 {short}"
                                                                    ))
                                                                })
                                                            })
                                                            .test_id("inspector-outbox-hash")
                                                            .text_xs()
                                                            .text_color(ui::muted_fg),
                                                        ),
                                                )
                                                .child(
                                                    text(move || {
                                                        if feishu_card.with(Option::is_some) {
                                                            "校验范围包含卡片内容"
                                                        } else {
                                                            "保存修改后会更新校验码"
                                                        }
                                                    })
                                                    .text_xs()
                                                    .text_color(ui::muted_fg),
                                                ),
                                        ),
                                )
                                // Revision history + one-click restore (Issue #464)
                                .child(outbox_revisions_section(
                                    store,
                                    id_revisions,
                                    ob_memo,
                                    has_unsaved,
                                ))
                                // Inline AI revision bar
                                .child(when(supports_ai, move || {
                                    let av = id_ai_val.clone();
                                    let ac = id_ai_chg.clone();
                                    let asub = id_ai_submit.clone();
                                    let abtn = id_ai_btn.clone();
                                    let cs = id_chip_short.clone();
                                    let cso = id_chip_soft.clone();
                                    let cdl = id_chip_deadline.clone();

                                    view()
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
                                                .child(section_label("让 AI 帮我改稿"))
                                                .child(when(
                                                    move || ai_pending.get(),
                                                    || {
                                                        text("AI 正在改稿中…")
                                                            .test_id("outbox-ai-loading")
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(ui::status_pending_color)
                                                    },
                                                )),
                                        )
                                        .child(
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .gap_1p5()
                                                .child(ime_input_field(
                                                    "outbox-ai-input",
                                                    "例如：更简短、语气更委婉、补截止日…",
                                                    move || ai_pending.get(),
                                                    move || {
                                                        store.read(|app| {
                                                            app.outbox_ai_instructions
                                                                .get(&av)
                                                                .cloned()
                                                                .unwrap_or_default()
                                                        })
                                                    },
                                                    move |v| {
                                                        store.set_outbox_ai_instruction(
                                                            ac.clone(),
                                                            v.to_owned(),
                                                        )
                                                    },
                                                    move |v| {
                                                        store.revise_outbox_with_ai(
                                                            asub.clone(),
                                                            v.to_owned(),
                                                        )
                                                    },
                                                ))
                                                .child(action_button(
                                                    "outbox-ai-send-btn",
                                                    "改稿",
                                                    false,
                                                    move || {
                                                        ai_pending.get()
                                                            || is_busy.get()
                                                            || store.read(|app| app.is_unpaired())
                                                    },
                                                    move || {
                                                        let instr = store.read_untracked(|app| {
                                                            app.outbox_ai_instructions
                                                                .get(&abtn)
                                                                .cloned()
                                                                .unwrap_or_default()
                                                        });
                                                        store.revise_outbox_with_ai(
                                                            abtn.clone(),
                                                            instr,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            view()
                                                .flex_row()
                                                .flex_wrap()
                                                .gap_1p5()
                                                .child(chip_button(
                                                    "outbox-ai-chip-short",
                                                    "更简短",
                                                    move || {
                                                        ai_pending.get()
                                                            || is_busy.get()
                                                            || store.read(|app| app.is_unpaired())
                                                    },
                                                    move || {
                                                        store.revise_outbox_with_ai(
                                                            cs.clone(),
                                                            "更简短".to_owned(),
                                                        )
                                                    },
                                                ))
                                                .child(chip_button(
                                                    "outbox-ai-chip-soft",
                                                    "更委婉",
                                                    move || {
                                                        ai_pending.get()
                                                            || is_busy.get()
                                                            || store.read(|app| app.is_unpaired())
                                                    },
                                                    move || {
                                                        store.revise_outbox_with_ai(
                                                            cso.clone(),
                                                            "更委婉".to_owned(),
                                                        )
                                                    },
                                                ))
                                                .child(chip_button(
                                                    "outbox-ai-chip-deadline",
                                                    "补截止日",
                                                    move || {
                                                        ai_pending.get()
                                                            || is_busy.get()
                                                            || store.read(|app| app.is_unpaired())
                                                    },
                                                    move || {
                                                        store.revise_outbox_with_ai(
                                                            cdl.clone(),
                                                            "补截止日".to_owned(),
                                                        )
                                                    },
                                                )),
                                        )
                                }))
                                // Paragraph-level AI review hunks
                                .child(when(
                                    {
                                        let id = outbox_id.clone();
                                        move || store.read(|app| !app.ai_hunks_for_outbox(&id).is_empty())
                                    },
                                    {
                                        let view_id = outbox_id.clone();
                                        move || {
                                        let id = view_id.clone();
                                        view()
                                            .test_id("outbox-ai-diff")
                                            .p_3()
                                            .gap_2()
                                            .border_1()
                                            .border_color(ui::border_color)
                                            .bg(ui::card_bg)
                                            .child(view().flex_row().items_center().justify_between()
                                                .child(text(move || SharedString::from(format!("剩余 {} 处修改", hunk_count.get()))).text_xs().font_weight(FontWeight::SEMIBOLD).text_color(ui::fg))
                                                .child(view().flex_row().gap_1p5()
                                                    .child(quiet_button("outbox-ai-accept-all", "全部采纳", || false, || false, { let id = id.clone(); move || store.decide_all_ai_hunks(id.clone(), true) }))
                                                    .child(quiet_button("outbox-ai-reject-all", "全部放弃", || false, || false, { let id = id.clone(); move || store.decide_all_ai_hunks(id.clone(), false) }))
                                                    .child(action_button("outbox-ai-save-reviewed", "保存已审阅改稿", true, move || hunk_count.get() > 0, { let id = id.clone(); move || store.save_reviewed_ai_hunks(id.clone()) })))
                                            )
                                            .child(each(computed({ let list_id = id.clone(); move || store.read(|app| app.ai_hunks_for_outbox(&list_id).to_vec()) }), |h| h.id, move |h_sig, _| {
                                                view().p_2().border_b_1().border_color(ui::border_color)
                                                    .child(text(move || h_sig.with(|h| SharedString::from(format!("原文：{}", h.before)))).text_xs().text_color(ui::muted_fg))
                                                    .child(text(move || h_sig.with(|h| SharedString::from(format!("改稿：{}", h.after)))).text_xs().text_color(ui::fg))
                                                    .child(view().flex_row().gap_1p5()
                                                        .child(quiet_button("ai-hunk-accept", "采纳", || false, || false, { let id = id.clone(); move || { let h = h_sig.get_untracked(); store.decide_ai_hunk(id.clone(), h.id, true) } }))
                                                        .child(quiet_button("ai-hunk-reject", "放弃", || false, || false, { let id = id.clone(); move || { let h = h_sig.get_untracked(); store.decide_ai_hunk(id.clone(), h.id, false) } })))
                                            }))
                                        }
                                    },
                                ))
                                // Preflight check chips
                                .child(when(
                                    move || checks.with(|list| !list.is_empty()),
                                    move || {
                                        view().flex_row().flex_wrap().gap_1p5().child(each(
                                            checks,
                                            |c: &PreflightCheck| c.name.clone(),
                                            |chk, _| {
                                                pill_badge(
                                                    move || {
                                                        chk.with(|c| {
                                                            let mark =
                                                                if c.ok { "通过" } else { "失败" };
                                                            let detail =
                                                                c.detail.as_deref().unwrap_or("");
                                                            SharedString::from(format!(
                                                                "{}：{mark} {detail}",
                                                                c.name
                                                            ))
                                                        })
                                                    },
                                                    false,
                                                )
                                            },
                                        ))
                                    },
                                )),
                        ),
                    )
                    // Fixed sticky bottom action bar (never scrolls out of viewport)
                    .child(
                        view()
                            .px_4()
                            .py_3()
                            .gap_2()
                            .border_t_1()
                            .border_color(ui::border_color)
                            .bg(ui::card_bg)
                            .child(
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        text(move || {
                                            ob_memo.with(|opt| {
                                                let Some(o) = opt else {
                                                    return SharedString::default();
                                                };
                                                let short: String =
                                                    o.content_hash.chars().take(8).collect();
                                                SharedString::from(format!(
                                                    "草稿 v{} · 校验码 {short}",
                                                    o.draft_version
                                                ))
                                            })
                                        })
                                        .text_xs()
                                        .text_color(ui::muted_fg),
                                    )
                                    .child(
                                        text(move || {
                                            if !is_pending_send() {
                                                ""
                                            } else if has_unsaved.get() {
                                                "有未保存的修改，保存后请再次确认发送"
                                            } else {
                                                "发送前会自动检查收件人和草稿版本"
                                            }
                                        })
                                        .text_xs()
                                        .text_color(ui::muted_fg),
                                    ),
                            )
                            .child(when(
                                move || ob_memo.with(|opt| opt.as_ref().is_some_and(|o| o.status == OutboxStatus::QueuedUnsent))
                                    && card_body_memo.with(|body| outbox_mentions_attachment(body)),
                                || view().test_id("outbox-attachment-reminder")
                                    .px_3().py_2().rounded(ui::radius).bg(ui::status_pending_soft)
                                    .child(text("正文提到了附件：当前外发通道仅发送文本内容，请确认是否需要先补充链接或另行附上文件。")
                                        .text_xs().line_height(px(18.0)).text_color(ui::fg)),
                            ))
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(when(is_pending_send, move || {
                                        let isnd = id_send.clone();
                                        let isv = id_save.clone();
                                        let ipf = id_pf.clone();
                                        let isim_outer = id_sim.clone();

                                        view()
                                            .flex_row()
                                            .items_center()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(action_button(
                                                "outbox-one-click-send",
                                                move || {
                                                    if is_queued_offline.get() {
                                                        return SharedString::from("已排队待发");
                                                    }
                                                    if is_busy.get() {
                                                        return SharedString::from("正在发送…");
                                                    }
                                                    ob_memo.with(|opt| match opt {
                                                        Some(o) if o.identity == Identity::Owner => {
                                                            SharedString::from("以我名义发出")
                                                        }
                                                        _ => SharedString::from("以机器人名义发出"),
                                                    })
                                                },
                                                true,
                                                move || {
                                                    is_busy.get() || is_stale.get() || ai_pending.get()
                                                        || store.read(|app| app.is_unpaired())
                                                },
                                                move || store.one_click_send_outbox(isnd.clone()),
                                            ))
                                            .child(when(
                                                move || has_unsaved.get(),
                                                move || {
                                                    let isv_inner = isv.clone();
                                                    action_button(
                                                        "inspector-outbox-save-btn",
                                                        "保存修改",
                                                        false,
                                                        move || {
                                                            is_busy.get()
                                                                || ai_pending.get()
                                                                || store.read(|app| app.is_unpaired())
                                                        },
                                                        move || {
                                                            store.save_outbox_edit(
                                                                isv_inner.clone(),
                                                            )
                                                        },
                                                    )
                                                },
                                            ))
                                            .child(quiet_button(
                                                "inspector-outbox-preflight-btn",
                                                "预检",
                                                || false,
                                                move || {
                                                    is_busy.get()
                                                        || is_stale.get()
                                                        || ai_pending.get()
                                                        || store.read(|app| app.is_unpaired())
                                                },
                                                move || store.run_outbox_preflight(ipf.clone()),
                                            ))
                                            .child(when(
                                                move || store.read(|app| app.show_demo_controls),
                                                move || {
                                                    let isim = isim_outer.clone();
                                                    quiet_button(
                                                        "inspector-sim-conflict-btn",
                                                        "模拟外部改稿",
                                                        || false,
                                                        || false,
                                                        move || {
                                                            store.simulate_stale_conflict(
                                                                isim.clone(),
                                                            )
                                                        },
                                                    )
                                                },
                                            ))
                                    }))
                                    .child(when(is_retryable, move || {
                                        let ir = id_retry.clone();
                                        let ird = id_retry_dis.clone();
                                        let isv_retry = id_save_retry.clone();

                                        view()
                                            .flex_row()
                                            .items_center()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(action_button(
                                                "inspector-outbox-retry-btn",
                                                move || {
                                                    if is_unknown() {
                                                        SharedString::from("重试发送（可能已发出）")
                                                    } else {
                                                        SharedString::from("重试发送")
                                                    }
                                                },
                                                !is_unknown(),
                                                move || {
                                                    !store.read(|app| app.can_retry_outbox(&ird))
                                                },
                                                move || store.retry_outbox(ir.clone()),
                                            ))
                                            .child(when(
                                                move || has_unsaved.get(),
                                                move || {
                                                    let isv_inner = isv_retry.clone();
                                                    action_button(
                                                        "inspector-outbox-save-btn",
                                                        "保存修改",
                                                        false,
                                                        || false,
                                                        move || {
                                                            store.save_outbox_edit(
                                                                isv_inner.clone(),
                                                            )
                                                        },
                                                    )
                                                },
                                            ))
                                    }))
                                    .child(when(can_discard, move || {
                                        let id_del = id_reject.clone();
                                        let id_del_dis = id_reject.clone();
                                        danger_button(
                                            "inspector-outbox-reject-btn",
                                            "删除待发",
                                            move || {
                                                is_busy.get()
                                                    || ai_pending.get()
                                                    || !store.read(|app| {
                                                        app.can_discard_outbox(&id_del_dis)
                                                    })
                                            },
                                            move || store.discard_outbox(id_del.clone()),
                                        )
                                    }))
                                    .child(when(
                                        move || {
                                            ob_memo.with(|opt| {
                                                opt.as_ref().is_some_and(|o| {
                                                    matches!(
                                                        o.status,
                                                        OutboxStatus::Sent | OutboxStatus::Rejected
                                                    )
                                                })
                                            })
                                        },
                                        move || {
                                            text(move || {
                                                ob_memo.with(|opt| match opt {
                                                    Some(o) if o.status == OutboxStatus::Sent => {
                                                        SharedString::from(
                                                            "已发出，可在原线程查看发送记录",
                                                        )
                                                    }
                                                    _ => SharedString::from("已删除，不会发出"),
                                                })
                                            })
                                            .text_xs()
                                            .text_color(ui::muted_fg)
                                        },
                                    )),
                            ),
                    )
            },
        ))
}

// ---------------------------------------------------------------- Outbox revision history (Issue #464)

/// Who wrote a revision, in plain words (`outbox_revisions.by_kind`).
fn revision_editor_label(by_kind: &str) -> &'static str {
    match by_kind {
        "owner" => "我",
        "agent" => "AI",
        "patrol" => "AI 巡检",
        "restore" => "恢复历史稿",
        _ => "系统",
    }
}

fn format_age(now: i64, ts: i64) -> String {
    let minutes = now.saturating_sub(ts).max(0) / 60_000;
    match minutes {
        0 => "刚刚".to_owned(),
        1..60 => format!("{minutes} 分钟前"),
        60..1440 => format!("{} 小时前", minutes / 60),
        _ => format!("{} 天前", minutes / 1440),
    }
}

/// First non-empty line of a revision, trimmed to a calm one-line preview.
fn revision_preview(text: &str) -> String {
    const MAX: usize = 60;
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("（空）");
    if line.chars().count() > MAX {
        format!("{}…", line.chars().take(MAX).collect::<String>())
    } else {
        line.to_owned()
    }
}

/// Statuses whose draft can still be rewritten, so an older revision may be restored over it.
const fn revision_restorable(status: OutboxStatus) -> bool {
    matches!(
        status,
        OutboxStatus::QueuedUnsent
            | OutboxStatus::Approved
            | OutboxStatus::Failed
            | OutboxStatus::AwaitingAuth
    )
}

/// `修订历史（N 版）`: newest-first snapshots of the draft; restoring one writes it back as a new
/// version (new hash, prior approval voided), never in place.
fn outbox_revisions_section(
    store: AppStore,
    outbox_id: OutboxId,
    ob_memo: Memo<Option<OutboxView>>,
    has_unsaved: Memo<bool>,
) -> impl IntoElement {
    let revisions = computed(move || {
        ob_memo.with(|o| o.as_ref().map(|o| o.revisions.clone()).unwrap_or_default())
    });
    let current = computed(move || ob_memo.with(|o| o.as_ref().map_or(0, |o| o.draft_version)));
    let restorable = computed(move || {
        ob_memo.with(|o| o.as_ref().is_some_and(|o| revision_restorable(o.status)))
    });
    // `None` follows the default: open once there is more than one version.
    let expanded_choice = signal::<Option<bool>>(None);
    let expanded = computed(move || {
        expanded_choice
            .get()
            .unwrap_or_else(|| revisions.with(|r| r.len() > 1))
    });

    when(
        move || revisions.with(|r| !r.is_empty()),
        move || {
            let outbox_id = outbox_id.clone();
            view()
                .test_id("outbox-revisions")
                .gap_1p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(section_label(move || {
                            revisions.with(|r| {
                                SharedString::from(format!("修订历史（{} 版）", r.len()))
                            })
                        }))
                        .child(quiet_button(
                            "outbox-revisions-toggle",
                            move || SharedString::from(if expanded.get() { "收起" } else { "展开" }),
                            || false,
                            || false,
                            move || expanded_choice.set(Some(!expanded.get_untracked())),
                        )),
                )
                .child(when(
                    move || expanded.get(),
                    move || {
                        let outbox_id = outbox_id.clone();
                        view()
                            .gap_1p5()
                            .child(
                                view()
                                    .rounded(ui::radius)
                                    .border_1()
                                    .border_color(ui::border_color)
                                    .overflow_hidden()
                                    .child(each(
                                        revisions,
                                        |r: &OutboxRevisionView| r.draft_version,
                                        move |rev, _| {
                                            let version = rev.get_untracked().draft_version;
                                            let restore_id = outbox_id.clone();
                                            let is_current =
                                                move || rev.with(|r| r.draft_version == current.get());
                                            view()
                                                .test_id(&format!("outbox-rev-{version}"))
                                                .flex_row()
                                                .items_center()
                                                .gap_2()
                                                .px_3()
                                                .py_2()
                                                .border_b_1()
                                                .border_color(ui::border_color)
                                                .child(pill_badge(
                                                    move || {
                                                        rev.with(|r| {
                                                            SharedString::from(
                                                                if r.draft_version == current.get() {
                                                                    format!("v{} · 当前", r.draft_version)
                                                                } else {
                                                                    format!("v{}", r.draft_version)
                                                                },
                                                            )
                                                        })
                                                    },
                                                    false,
                                                ))
                                                .child(
                                                    view()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .gap_0p5()
                                                        .child(
                                                            text(move || {
                                                                let now = store.read(|app| app.timeline_now_ms());
                                                                rev.with(|r| {
                                                                    SharedString::from(format!(
                                                                        "{} · {}",
                                                                        revision_editor_label(&r.by_kind),
                                                                        format_age(now, r.ts)
                                                                    ))
                                                                })
                                                            })
                                                            .text_xs()
                                                            .tabular_nums()
                                                            .text_color(ui::muted_fg),
                                                        )
                                                        .child(
                                                            text(move || {
                                                                rev.with(|r| {
                                                                    SharedString::from(revision_preview(&r.text))
                                                                })
                                                            })
                                                            .test_id(&format!("outbox-rev-preview-{version}"))
                                                            .text_xs()
                                                            .number_of_lines(1)
                                                            .text_color(ui::fg),
                                                        ),
                                                )
                                                .child(when(
                                                    move || !is_current() && restorable.get(),
                                                    move || {
                                                        let restore_id = restore_id.clone();
                                                        quiet_button(
                                                            &format!("outbox-restore-rev-{version}"),
                                                            "恢复此版本",
                                                            || false,
                                                            move || {
                                                                has_unsaved.get()
                                                                    || store.read(|app| app.is_unpaired())
                                                            },
                                                            move || {
                                                                store.restore_outbox_revision(
                                                                    restore_id.clone(),
                                                                    version,
                                                                );
                                                            },
                                                        )
                                                    },
                                                ))
                                        },
                                    )),
                            )
                            .child(when(
                                move || restorable.get(),
                                move || {
                                    text(move || {
                                        SharedString::from(if has_unsaved.get() {
                                            "有未保存的手改，先保存后再恢复历史版本。"
                                        } else {
                                            "恢复历史版本会生成新版草稿并作废旧审批，需重新确认后发送。"
                                        })
                                    })
                                    .test_id("outbox-revisions-note")
                                    .text_xs()
                                    .text_color(ui::muted_fg)
                                },
                            ))
                    },
                ))
        },
    )
}

// ---------------------------------------------------------------- Mode 2: Approval inspector

/// The approval card plus its 3-tier snooze chips while it is still pending (DESIGN §触1.1).
fn approval_inspector_body(store: AppStore, approval_id: ApprovalId) -> impl IntoElement {
    scroll().flex_1().child(
        view()
            .p_4()
            .gap_3()
            .child(approval_detail_card(store, approval_id.clone()))
            .child(snooze_row(store, approval_id, SnoozeHost::Inspector)),
    )
}

// ---------------------------------------------------------------- Mode 3: Thread artifacts (HTML / Diff / Progress)

fn thread_artifact_inspector_body(store: AppStore) -> impl IntoElement {
    let remembered_html_path = signal::<Option<String>>(None);
    let active_tab = computed(move || {
        store.read(|app| match &app.inspector {
            Some(InspectorState::ThreadArtifact(tab)) => Some(tab.clone()),
            _ => None,
        })
    });
    effect(move || {
        if let Some(ThreadArtifactTab::HtmlPreview { path, .. }) = active_tab.get() {
            remembered_html_path.set(Some(path));
        }
    });
    let has_html_tab = computed(move || {
        remembered_html_path.with(Option::is_some)
            || store.read(|app| app.last_opened_html.is_some())
    });
    let files = computed(move || store.read(|app| app.active_lane_diffs()));

    view()
        .flex_1()
        .min_h(px(0.0))
        // Sub-tab switcher
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_1()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(ui::border_color)
                .child(tab_button(
                    "inspector-tab-files",
                    "产物与文件",
                    move || matches!(active_tab.get(), Some(ThreadArtifactTab::Files)),
                    move || store.open_files_inspector(),
                ))
                .child(when(
                    move || has_html_tab.get(),
                    move || {
                        tab_button(
                            "inspector-tab-html",
                            "HTML 预览",
                            move || {
                                matches!(
                                    active_tab.get(),
                                    Some(ThreadArtifactTab::HtmlPreview { .. })
                                )
                            },
                            move || {
                                let path = remembered_html_path.get_untracked().or_else(|| {
                                    store.read_untracked(|app| app.last_opened_html.clone())
                                });
                                if let Some(path) = path {
                                    store.open_html_artifact_inspector(path);
                                }
                            },
                        )
                    },
                ))
                .child(tab_button(
                    "inspector-tab-diff",
                    "变更 Diff",
                    move || matches!(active_tab.get(), Some(ThreadArtifactTab::Diff)),
                    move || store.open_diff_inspector(None),
                ))
                .child(tab_button(
                    "inspector-tab-progress",
                    "协作",
                    move || matches!(active_tab.get(), Some(ThreadArtifactTab::Progress)),
                    move || store.open_progress_inspector(),
                )),
        )
        // 产物与文件 tab (default)
        .child(when(
            move || matches!(active_tab.get(), Some(ThreadArtifactTab::Files)),
            move || files_tab_body(store),
        ))
        // HTML Preview tab
        .child(when(
            move || {
                matches!(
                    active_tab.get(),
                    Some(ThreadArtifactTab::HtmlPreview { .. })
                )
            },
            move || {
                let html_path = computed(move || {
                    active_tab.with(|t| match t {
                        Some(ThreadArtifactTab::HtmlPreview { path, .. }) => path.clone(),
                        _ => String::new(),
                    })
                });
                let html_content = computed(move || {
                    active_tab.with(|t| match t {
                        Some(ThreadArtifactTab::HtmlPreview { html, .. }) => html.clone(),
                        _ => None,
                    })
                });
                let html_error = computed(move || {
                    active_tab.with(|t| match t {
                        Some(ThreadArtifactTab::HtmlPreview { error, .. }) => error.clone(),
                        _ => None,
                    })
                });

                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .p_4()
                    .gap_3()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                text(move || SharedString::from(html_path.get()))
                                    .test_id("inspector-html-path")
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_xs()
                                    .number_of_lines(1)
                                    .text_color(ui::muted_fg),
                            )
                            .child(action_button(
                                "inspector-html-browser-btn",
                                "系统浏览器打开",
                                false,
                                move || html_path.with(String::is_empty),
                                move || store.open_html_in_browser(html_path.get_untracked()),
                            )),
                    )
                    .child(when(
                        move || html_content.with(Option::is_some),
                        move || {
                            let pages = computed(move || vec![html_path.get()]);
                            view().flex_1().min_h(px(280.0)).child(each(
                                pages,
                                |p: &String| p.clone(),
                                move |p_sig, _| {
                                    let p = p_sig.get_untracked();
                                    html_artifact_webview_for_path(
                                        (!p.is_empty()).then_some(p),
                                        None,
                                        move || html_content.get().unwrap_or_default(),
                                    )
                                },
                            ))
                        },
                    ))
                    .child(when(
                        move || html_content.with(Option::is_none),
                        move || {
                            view()
                                .p_4()
                                .gap_2()
                                .rounded(ui::radius)
                                .border_1()
                                .border_color(ui::border_color)
                                .bg(ui::card_bg)
                                .child(
                                    text("无法在活页内直接预览此 HTML 文件")
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ui::fg),
                                )
                                .child(
                                    text(move || {
                                        SharedString::from(html_error.get().unwrap_or_else(|| {
                                            "文件不可读或超出预览限制".to_owned()
                                        }))
                                    })
                                    .test_id("inspector-html-error")
                                    .text_xs()
                                    .text_color(ui::muted_fg),
                                )
                        },
                    ))
            },
        ))
        // Diff tab
        .child(when(
            move || matches!(active_tab.get(), Some(ThreadArtifactTab::Diff)),
            move || {
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .p_4()
                    .gap_2p5()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                text("变更 Diff")
                                    .test_id("diff-inspector-title")
                                    .text_sm()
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
                    .child(view().flex_row().flex_wrap().gap_1p5().child(each(
                        files,
                        |f: &ParsedFileDiff| f.path.clone(),
                        move |f_sig, idx| {
                            let path = f_sig.get_untracked().path;
                            let path_press = path.clone();
                            let btn_id = format!("diff-file-{}", idx.get_untracked());
                            chip_button(
                                &btn_id,
                                move || {
                                    f_sig.with(|f| {
                                        SharedString::from(format!(
                                            "{} (+{} -{})",
                                            f.path, f.added, f.removed
                                        ))
                                    })
                                },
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
            },
        ))
        // Progress tab
        .child(when(
            move || matches!(active_tab.get(), Some(ThreadArtifactTab::Progress)),
            move || progress_board(store),
        ))
}

#[derive(Clone, PartialEq)]
struct Sibling {
    id: LaneId,
    title: String,
    agent: String,
    age: String,
    status: &'static str,
    signal: SiblingSignal,
}

#[derive(Clone, Copy, PartialEq)]
enum SiblingSignal {
    Running,
    Review,
    Unread,
    Quiet,
}

fn siblings(app: &DesktopAppState) -> Vec<Sibling> {
    let Some(pid) = app.active_thread().and_then(|t| t.project_id.as_ref()) else {
        return vec![];
    };
    let active: std::collections::HashSet<_> = app
        .running_and_review_threads()
        .into_iter()
        .map(|t| &t.id)
        .collect();
    let now = app.timeline_now_ms();
    let data = &app.session.store;
    data.threads_for_project(pid)
        .into_iter()
        .filter(|t| t.id != app.active_lane)
        .map(|t| {
            let (signal, status) = if t.current_run.is_some() || t.status == ThreadStatus::Running {
                (SiblingSignal::Running, "运行中")
            } else if active.contains(&t.id) {
                (SiblingSignal::Review, "待复核")
            } else if t.status == ThreadStatus::Waiting {
                (SiblingSignal::Review, format_thread_status(t.status))
            } else if app.is_thread_unread(&t.id) {
                (SiblingSignal::Unread, "未读")
            } else {
                (SiblingSignal::Quiet, format_thread_status(t.status))
            };
            let agent = t
                .current_run
                .as_ref()
                .and_then(|id| data.runs.get(id))
                .map(|r| &r.agent)
                .or(t.agent_override.as_ref())
                .map(|spec| agent_spec_label(Some(spec)))
                .or_else(|| {
                    data.roles
                        .as_ref()?
                        .roles
                        .get(&t.role)
                        .map(format_role_binding)
                })
                .unwrap_or_else(|| "跟随角色默认模型".to_owned());
            let minutes = now.saturating_sub(t.last_item_at.unwrap_or(t.created_at)) / 60_000;
            let age = match minutes {
                ..=0 => "刚刚".into(),
                1..60 => format!("{minutes} 分钟前"),
                60..1440 => format!("{} 小时前", minutes / 60),
                _ => format!("{} 天前", minutes / 1440),
            };
            Sibling {
                id: t.id.clone(),
                title: t
                    .title
                    .clone()
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| "未命名线程".into()),
                agent,
                age,
                status,
                signal,
            }
        })
        .collect()
}

fn sibling_row(store: AppStore, row: ReadSignal<Sibling>) -> impl IntoElement {
    let id = row.with_untracked(|t| t.id.clone());
    view()
        .test_id(&format!("sibling-{}", id.0))
        .flex_row()
        .items_center()
        .gap_3()
        .py_3()
        .border_b_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .child(
                    text(move || row.with(|t| SharedString::from(t.title.clone())))
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .number_of_lines(2)
                        .text_color(ui::fg),
                )
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(status_dot(move || {
                            row.with(|t| match t.signal {
                                SiblingSignal::Running => ui::status_online_color(),
                                SiblingSignal::Review => ui::status_pending_color(),
                                SiblingSignal::Unread => ui::status_unread_color(),
                                SiblingSignal::Quiet => ui::muted_fg(),
                            })
                        }))
                        .child(
                            text(move || row.with(|t| t.status))
                                .text_xs()
                                .text_color(ui::fg),
                        )
                        .child(
                            text(move || row.with(|t| SharedString::from(t.age.clone())))
                                .text_xs()
                                .tabular_nums()
                                .text_color(ui::muted_fg),
                        )
                        .child(pill_badge(
                            move || row.with(|t| SharedString::from(t.agent.clone())),
                            false,
                        )),
                ),
        )
        .child(action_button(
            &format!("sibling-switch-{}", id.0),
            "切换",
            false,
            || false,
            move || store.select_thread(id.clone()),
        ))
}

fn progress_card(
    id: &str,
    label: &'static str,
    progress: Memo<Option<ProgressView>>,
    field: fn(&ProgressView) -> &str,
) -> impl IntoElement + use<> {
    view()
        .test_id(id)
        .p_3()
        .gap_1p5()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        .child(section_label(label))
        .child(
            text(move || {
                progress.with(|p| {
                    let body = p
                        .as_ref()
                        .map(field)
                        .map(str::trim)
                        .filter(|v| !v.is_empty());
                    SharedString::from(body.unwrap_or("尚未记录").to_owned())
                })
            })
            .text_sm()
            .line_height(px(22.0))
            .text_color(ui::fg),
        )
}

fn progress_board(store: AppStore) -> impl IntoElement {
    let rows = computed(move || store.read(siblings));
    let progress = computed(move || {
        store.read(|app| {
            app.session
                .store
                .progress_by_lane
                .get(&app.active_lane)
                .cloned()
        })
    });
    let board = when(
        move || store.read(|app| app.active_thread().is_some_and(|t| t.project_id.is_some())),
        move || {
            view()
                .test_id("project-siblings")
                .gap_1()
                .child(section_label("项目线程协作板"))
                .child(when(
                    move || rows.with(Vec::is_empty),
                    || {
                        text("这个项目只有当前线程。到项目页点「新线程」即可并行处理其他工作。")
                            .text_sm()
                            .line_height(px(22.0))
                            .text_color(ui::muted_fg)
                    },
                ))
                .child(each(
                    rows,
                    |row| row.id.clone(),
                    move |row, _| sibling_row(store, row),
                ))
        },
    );
    let summary = view()
        .test_id("progress-summary")
        .gap_3()
        .child(section_label("当前线程进度记录"))
        .child(when(
            move || progress.with(Option::is_none),
            || {
                text("当前线程暂无进度记录。请在对话中让助手整理进度，目标与下一步会显示在这里。")
                    .test_id("progress-empty")
                    .text_sm()
                    .line_height(px(22.0))
                    .text_color(ui::muted_fg)
            },
        ))
        .child(when(
            move || progress.with(Option::is_some),
            move || {
                view()
                    .gap_3()
                    .child(progress_card("progress-goal", "目标", progress, |p| {
                        &p.goal
                    }))
                    .child(progress_card("progress-done", "已完成", progress, |p| {
                        &p.done
                    }))
                    .child(progress_card("progress-next", "下一步", progress, |p| {
                        &p.next
                    }))
                    .child(progress_card(
                        "progress-constraints",
                        "约束边界",
                        progress,
                        |p| &p.constraints,
                    ))
            },
        ));
    scroll()
        .flex_1()
        .child(view().p_4().gap_5().child(board).child(summary))
}

// ---------------------------------------------------------------- Mode 4: Event evidence card

fn quote_callout(test_id: &str, quote: impl IntoReactive<SharedString>) -> impl IntoElement {
    view()
        .test_id(test_id)
        .px_3()
        .py_2p5()
        .border_l(px(3.0))
        .border_l_color(ui::border_color)
        .bg(ui::card_bg)
        .child(
            text(quote)
                .text_sm()
                .italic()
                .line_height(px(22.0))
                .text_color(ui::fg),
        )
}

/// `event` follows `app.inspector`: an assignment or dismissal shows only after the hub
/// committed it, so a failed write leaves the controls in place.
fn event_inspector_body(store: AppStore, event: ReadSignal<ProjectEventView>) -> impl IntoElement {
    scroll().flex_1().child(
        view()
            .test_id("inspector-event")
            .p_5()
            .gap_4()
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(status_dot(move || {
                        event.with(|e| ui::event_category_color(e.category))
                    }))
                    .child(
                        text(move || {
                            event.with(|e| SharedString::from(format_event_category(e.category)))
                        })
                        .test_id("inspector-event-category")
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || {
                            if event.with(|e| e.category == ProjectEventCategory::Blocker) {
                                ui::status_pending_color()
                            } else {
                                ui::fg()
                            }
                        }),
                    )
                    .child(
                        text(move || {
                            let (offset, project) = store.read(|app| {
                                let project = event.with(|e| {
                                    e.project_id
                                        .as_ref()
                                        .and_then(|pid| app.session.store.projects.get(pid))
                                        .map(|p| p.name.clone())
                                });
                                (app.timeline_utc_offset_minutes, project)
                            });
                            event.with(|e| {
                                let (y, m, d) = civil_from_days(local_day(e.occurred_at, offset));
                                SharedString::from(format!(
                                    "{y:04}-{m:02}-{d:02} {} · {}",
                                    format_clock(e.occurred_at, offset),
                                    project.unwrap_or_else(|| "未归项".to_owned())
                                ))
                            })
                        })
                        .text_xs()
                        .tabular_nums()
                        .text_color(ui::muted_fg),
                    ),
            )
            .child(
                text(move || event.with(|e| SharedString::from(event_headline(e))))
                    .test_id("inspector-event-title")
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ui::fg),
            )
            .child(when(
                move || event.with(|e| event_distinct_summary(e).is_some()),
                move || {
                    view().gap_1().child(section_label("内容摘要")).child(
                        text(move || {
                            event.with(|e| {
                                SharedString::from(
                                    event_distinct_summary(e).unwrap_or_default().to_owned(),
                                )
                            })
                        })
                        .test_id("inspector-event-summary")
                        .text_sm()
                        .line_height(px(22.0))
                        .text_color(ui::fg),
                    )
                },
            ))
            .child(when(
                move || event.with(|e| e.quote.as_deref().is_some_and(|q| !q.trim().is_empty())),
                move || {
                    view()
                        .test_id("inspector-event-quote")
                        .gap_1p5()
                        .child(section_label("正文摘录"))
                        .child(
                            view()
                                .p_3()
                                .rounded(ui::radius)
                                .border_1()
                                .border_color(ui::border_color)
                                .bg(ui::card_bg)
                                .child(streaming_markdown_view(
                                    move || event.with(|e| e.quote.clone().unwrap_or_default()),
                                    || false,
                                )),
                        )
                },
            ))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(section_label("出处"))
                    .child(
                        text(move || {
                            event.with(|e| {
                                SharedString::from(format_event_source(&e.source).to_owned())
                            })
                        })
                        .test_id("inspector-event-source")
                        .text_xs()
                        .text_color(ui::muted_fg),
                    )
                    .child(when(
                        move || event.with(|e| e.source_path.is_some()),
                        move || {
                            quiet_button(
                                "inspector-event-open-source",
                                "查看源文件",
                                || false,
                                || false,
                                move || {
                                    if let Some(path) =
                                        event.with_untracked(|e| e.source_path.clone())
                                    {
                                        store.open_file_preview(path);
                                    }
                                },
                            )
                        },
                    ))
                    .child(when(
                        move || event.with(|e| e.source_url.is_some()),
                        move || {
                            quiet_button(
                                "inspector-event-open-url",
                                "打开原链接",
                                || false,
                                || false,
                                move || {
                                    if let Some(url) =
                                        event.with_untracked(|e| e.source_url.clone())
                                    {
                                        store.open_markdown_link(url, None);
                                    }
                                },
                            )
                        },
                    )),
            )
            // Unassigned non-outbox events can be filed via a compact grouped dropdown or
            // dismissed as belonging to no project (avoids a 20+ chip wall in the inspector).
            .child(when(
                move || event.with(|e| e.project_id.is_none() && e.outbox_id.is_none()),
                move || {
                    view().gap_1p5().child(section_label("归属处理")).child(
                        view()
                            .flex_row()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(menu_select(
                                "inspector-event-assign-menu",
                                "归入项目",
                                "归入项目…",
                                176.0,
                                move || {
                                    store.read(|app| {
                                        app.grouped_projects()
                                            .into_iter()
                                            .flat_map(|(group, list)| {
                                                list.into_iter().map(move |p| {
                                                    MenuOption::new(p.id.0.clone(), p.name.clone())
                                                        .group(group.clone())
                                                })
                                            })
                                            .collect()
                                    })
                                },
                                || None,
                                move || store.read(|app| app.is_unpaired()),
                                move |pid: &str| {
                                    let ev_id = event.with_untracked(|e| e.id.clone());
                                    store.assign_misc_event(ev_id, ProjectId::from(pid));
                                },
                            ))
                            .child(quiet_button(
                                "inspector-event-dismiss",
                                "不归项",
                                || false,
                                move || store.read(|app| app.is_unpaired()),
                                move || {
                                    let ev_id = event.with_untracked(|e| e.id.clone());
                                    store.dismiss_misc_event(ev_id);
                                },
                            )),
                    )
                },
            ))
            // Footer only when it has an action, so no orphan divider is drawn.
            .child(when(
                move || {
                    event.with(|e| e.thread_id.is_some() || e.outbox_id.is_some())
                        || store.read(|app| !app.is_unpaired())
                },
                move || {
                    view()
                        .test_id("inspector-event-footer")
                        .flex_row()
                        .flex_wrap()
                        .gap_2()
                        .pt_3()
                        .border_t_1()
                        .border_color(ui::border_color)
                        .child(when(
                            move || event.with(|e| e.thread_id.is_some()),
                            move || {
                                action_button(
                                    "inspector-event-jump-thread",
                                    "回到原线程",
                                    false,
                                    || false,
                                    move || {
                                        if let Some(lane) =
                                            event.with_untracked(|e| e.thread_id.clone())
                                        {
                                            store.select_thread(lane);
                                        }
                                    },
                                )
                            },
                        ))
                        .child(when(
                            move || event.with(|e| e.outbox_id.is_some()),
                            move || {
                                action_button(
                                    "inspector-event-open-outbox",
                                    "查看外发",
                                    false,
                                    || false,
                                    move || {
                                        if let Some(ob) =
                                            event.with_untracked(|e| e.outbox_id.clone())
                                        {
                                            store.open_outbox_inspector(ob);
                                        }
                                    },
                                )
                            },
                        ))
                        .child(when(
                            move || store.read(|app| !app.is_unpaired()),
                            move || {
                                action_button(
                                    "inspector-event-follow-up",
                                    move || {
                                        SharedString::from(
                                            if event.with(|e| e.project_id.is_some()) {
                                                "开线程跟进"
                                            } else {
                                                "就此开线程跟进"
                                            },
                                        )
                                    },
                                    true,
                                    || false,
                                    move || store.follow_up_event(event.get_untracked()),
                                )
                            },
                        ))
                },
            )),
    )
}

// ---------------------------------------------------------------- Mode 5: KB hit quote card

fn kb_hit_inspector_body(store: AppStore, hit: ReadSignal<KbHitView>) -> impl IntoElement {
    scroll().flex_1().child(
        view()
            .test_id("inspector-kb-hit")
            .p_5()
            .gap_4()
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(pill_badge(
                        move || hit.with(|h| SharedString::from(super::knowledge::source_label(h))),
                        false,
                    ))
                    .child(
                        text(move || {
                            hit.with(|h| {
                                SharedString::from(format!(
                                    "更新于 {}",
                                    format_kb_updated_at(&h.updated_at)
                                ))
                            })
                        })
                        .text_xs()
                        .tabular_nums()
                        .text_color(ui::muted_fg),
                    ),
            )
            .child(
                text(move || hit.with(|h| SharedString::from(h.title.clone())))
                    .test_id("inspector-kb-title")
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ui::fg),
            )
            .child(when(
                move || hit.with(|h| !h.heading.trim().is_empty()),
                move || {
                    text(move || hit.with(|h| SharedString::from(h.heading.clone())))
                        .test_id("inspector-kb-heading")
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::fg)
                },
            ))
            .child(quote_callout("inspector-kb-snippet", move || {
                hit.with(|h| SharedString::from(h.snippet.clone()))
            }))
            .child(
                text(move || {
                    let engine = store.read(|app| {
                        app.kb_explorer_reply
                            .as_ref()
                            .or(app.kb_search_reply.as_ref())
                            .map(|r| {
                                format!(
                                    "{} · {}",
                                    format_kb_engine(&r.source),
                                    format_kb_freshness(&r.freshness)
                                )
                            })
                            .or_else(|| {
                                app.kb_overview.as_ref().map(|o| {
                                    format!(
                                        "{} · {}",
                                        format_kb_engine(&o.engine),
                                        format_kb_freshness(&o.freshness)
                                    )
                                })
                            })
                            .unwrap_or_else(|| "本地知识库".to_owned())
                    });
                    hit.with(|h| SharedString::from(format!("只读 · {engine} · {}", h.artifact_id)))
                })
                .test_id("inspector-kb-provenance")
                .text_xs()
                .text_color(ui::muted_fg),
            ),
    )
}

// ---------------------------------------------------------------- Mode 6: Declared project view (Issue #464)

/// What a view's `refresh_action` / `start_action` id names in its project.
#[derive(Clone, PartialEq)]
enum ViewTrigger {
    Action(ActionId),
    Automation(String),
}

fn resolve_view_trigger(project: &ProjectView, id: Option<&str>) -> Option<ViewTrigger> {
    let id = id?;
    if project.actions.iter().any(|a| a.id.0 == id) {
        Some(ViewTrigger::Action(ActionId::from(id)))
    } else if project.automations.iter().any(|a| a.id == id) {
        Some(ViewTrigger::Automation(id.to_owned()))
    } else {
        None
    }
}

/// Runs a view's trigger through the same paths as the dossier buttons, so `confirm: true` actions
/// still raise the dossier's confirmation banner.
fn fire_view_trigger(store: AppStore, project_id: ProjectId, trigger: ViewTrigger) {
    match trigger {
        ViewTrigger::Action(action) => store.request_action(project_id, action),
        ViewTrigger::Automation(id) => store.run_project_automation(project_id, id),
    }
}

/// Plain bordered notice used for the loading / error / offline states of a project view.
fn view_notice(test_id: &str, title: impl IntoReactive<SharedString>) -> View {
    view()
        .test_id(test_id)
        .p_4()
        .gap_2()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        .child(
            text(title)
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::fg),
        )
}

fn project_view_inspector_body(
    store: AppStore,
    project_id: ProjectId,
    view_id: String,
) -> impl IntoElement {
    let (pid_e, vid_e) = (project_id.clone(), view_id.clone());
    let entry = computed(move || {
        store.read(|app| {
            app.session
                .store
                .projects
                .get(&pid_e)
                .and_then(|p| p.views.iter().find(|v| v.id == vid_e).cloned())
        })
    });
    let pid_t = project_id.clone();
    let triggers = computed(move || {
        store.read(|app| {
            let Some(p) = app.session.store.projects.get(&pid_t) else {
                return (None, None);
            };
            entry.with(|e| match e {
                Some(e) => (
                    resolve_view_trigger(p, e.refresh_action.as_deref()),
                    resolve_view_trigger(p, e.start_action.as_deref()),
                ),
                None => (None, None),
            })
        })
    });
    let is_html = computed(move || {
        entry.with(|e| {
            e.as_ref()
                .is_some_and(|e| e.kind == ProjectViewKind::HtmlFile)
        })
    });
    let is_loopback = computed(move || {
        entry.with(|e| {
            e.as_ref()
                .is_some_and(|e| e.kind == ProjectViewKind::LoopbackApp)
        })
    });

    // HTML file state (only meaningful while this view is the open one).
    let (pid_c, vid_c) = (project_id.clone(), view_id.clone());
    let content = computed(move || {
        store.read(|app| {
            app.project_view_content
                .as_ref()
                .filter(|c| c.project_id == pid_c && c.view_id == vid_c)
                .cloned()
        })
    });
    let html_loading = computed(move || store.read(|app| app.project_view_loading));
    let html_error = computed(move || store.read(|app| app.project_view_error.clone()));

    // Loopback health state.
    let key_h = (project_id.clone(), view_id.clone());
    let key_l = key_h.clone();
    let health = computed(move || store.read(|app| app.project_view_health.get(&key_h).cloned()));
    let probing =
        computed(move || store.read(|app| app.project_view_health_loading.contains(&key_l)));

    let browser_target = computed(move || {
        entry.with(|e| {
            let e = e.as_ref()?;
            match e.kind {
                ProjectViewKind::HtmlFile => content
                    .with(|c| c.as_ref().map(|c| c.resolved_path.clone()))
                    .or_else(|| e.resolved_path.clone())
                    .filter(|p| ui::webview::is_local_html_path(p)),
                ProjectViewKind::LoopbackApp => ui::webview::validate_loopback_url(&e.target).ok(),
            }
        })
    });

    let (pid_refresh, vid_refresh) = (project_id.clone(), view_id.clone());
    let refresh = move || {
        if is_html.get_untracked() {
            store.refresh_open_project_view();
        } else {
            store.probe_project_view_health(pid_refresh.clone(), vid_refresh.clone());
        }
    };
    let refresh_bar = refresh.clone();
    let refresh_retry = refresh.clone();
    let refresh_reprobe = refresh;
    let pid_regen = project_id.clone();
    let pid_gen = project_id.clone();
    let pid_start = project_id;

    let utility_bar = move || {
        let refresh_bar = refresh_bar.clone();
        let pid_regen = pid_regen.clone();
        view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(ui::border_color)
            .child(
                view()
                    .test_id("project-view-heading")
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .min_w(px(0.0))
                    .child(
                        text(move || {
                            entry.with(|e| {
                                SharedString::from(
                                    e.as_ref().map(|e| e.title.clone()).unwrap_or_default(),
                                )
                            })
                        })
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .number_of_lines(1)
                        .text_color(ui::fg),
                    )
                    .child(pill_badge(
                        move || {
                            SharedString::from(if is_html.get() {
                                "本地页面"
                            } else {
                                "本地应用"
                            })
                        },
                        false,
                    )),
            )
            .child(view().flex_1())
            .child(quiet_button(
                "project-view-refresh-btn",
                "刷新",
                || false,
                move || {
                    if is_html.get() {
                        html_loading.get()
                    } else {
                        probing.get()
                    }
                },
                refresh_bar,
            ))
            .child(when(
                move || is_html.get() && triggers.with(|t| t.0.is_some()),
                move || {
                    let pid = pid_regen.clone();
                    quiet_button(
                        "project-view-regenerate-btn",
                        "重新生成",
                        || false,
                        move || store.read(|app| app.is_unpaired()),
                        move || {
                            if let Some(t) = triggers.with_untracked(|t| t.0.clone()) {
                                fire_view_trigger(store, pid.clone(), t);
                            }
                        },
                    )
                },
            ))
            .child(action_button(
                "project-view-browser-btn",
                "系统浏览器打开",
                false,
                move || browser_target.with(Option::is_none),
                move || {
                    if let Some(target) = browser_target.get_untracked() {
                        store.open_html_in_browser(target);
                    }
                },
            ))
    };

    let html_area = move || {
        let gen_pid = pid_gen.clone();
        let retry = refresh_retry.clone();
        view()
            .flex_1()
            .min_h(px(0.0))
            .gap_2()
            // Loaded: WebView keyed by path + digest so a regenerated file remounts fresh.
            .child(when(
                move || content.with(Option::is_some) && html_error.with(Option::is_none),
                move || {
                    let pages = computed(move || {
                        content.with(|c| {
                            c.as_ref()
                                .map(|c| {
                                    vec![(
                                        c.resolved_path.clone(),
                                        c.sha256.clone(),
                                        c.mtime_ms.unwrap_or_default(),
                                    )]
                                })
                                .unwrap_or_default()
                        })
                    });
                    view()
                        .flex_1()
                        .min_h(px(280.0))
                        .gap_1p5()
                        .child(each(
                            pages,
                            |(p, sha, mtime): &(String, String, i64)| format!("{p}#{sha}#{mtime}"),
                            move |page, _| {
                                let (path, _, mtime) = page.get_untracked();
                                html_artifact_webview_for_path(
                                    (!path.is_empty()).then_some(path),
                                    u64::try_from(mtime).ok(),
                                    move || {
                                        content.with(|c| {
                                            c.as_ref().map(|c| c.html.clone()).unwrap_or_default()
                                        })
                                    },
                                )
                            },
                        ))
                        .child(
                            text(move || {
                                let offset = store.read(|app| app.timeline_utc_offset_minutes);
                                content.with(|c| {
                                    let Some(c) = c else {
                                        return SharedString::default();
                                    };
                                    let sha: String = c.sha256.chars().take(12).collect();
                                    SharedString::from(match c.mtime_ms {
                                        Some(ts) => format!(
                                            "更新于 {} · 校验 {sha}",
                                            format_clock(ts, offset)
                                        ),
                                        None => format!("校验 {sha}"),
                                    })
                                })
                            })
                            .test_id("project-view-meta")
                            .text_xs()
                            .tabular_nums()
                            .text_color(ui::muted_fg),
                        )
                },
            ))
            .child(when(
                move || {
                    content.with(Option::is_none)
                        && html_error.with(Option::is_none)
                        && html_loading.get()
                },
                || view_notice("project-view-loading", "正在读取页面…"),
            ))
            .child(when(
                move || html_error.with(Option::is_some) && !html_loading.get(),
                move || {
                    let gen_pid = gen_pid.clone();
                    let retry = retry.clone();
                    view_notice("project-view-error", "暂时无法显示这个页面")
                        .child(
                            text(move || SharedString::from(html_error.get().unwrap_or_default()))
                                .test_id("project-view-error-text")
                                .text_xs()
                                .text_color(ui::muted_fg),
                        )
                        .child(
                            view()
                                .flex_row()
                                .gap_2()
                                .child(action_button(
                                    "project-view-retry-btn",
                                    "重试",
                                    false,
                                    || false,
                                    retry,
                                ))
                                .child(when(
                                    move || triggers.with(|t| t.0.is_some()),
                                    move || {
                                        let pid = gen_pid.clone();
                                        action_button(
                                            "project-view-generate-btn",
                                            "立即生成",
                                            true,
                                            move || store.read(|app| app.is_unpaired()),
                                            move || {
                                                if let Some(t) =
                                                    triggers.with_untracked(|t| t.0.clone())
                                                {
                                                    fire_view_trigger(store, pid.clone(), t);
                                                }
                                            },
                                        )
                                    },
                                )),
                        )
                },
            ))
    };

    let loopback_area = move || {
        let start_pid = pid_start.clone();
        let reprobe = refresh_reprobe.clone();
        let online = computed(move || health.with(|h| h.as_ref().is_some_and(|h| h.online)));
        view()
            .flex_1()
            .min_h(px(0.0))
            .gap_2()
            .child(when(
                move || probing.get() && health.with(Option::is_none),
                || view_notice("project-view-probing", "正在检测本地服务…"),
            ))
            .child(when(
                move || online.get(),
                move || {
                    let urls = computed(move || {
                        entry.with(|e| {
                            e.as_ref()
                                .map(|e| vec![e.target.clone()])
                                .unwrap_or_default()
                        })
                    });
                    view()
                        .flex_1()
                        .min_h(px(280.0))
                        .gap_1p5()
                        .child(
                            view()
                                .test_id("project-view-online")
                                .flex_row()
                                .items_center()
                                .gap_1p5()
                                .child(status_dot(ui::status_online_color))
                                .child(
                                    text(move || {
                                        health.with(|h| {
                                            SharedString::from(
                                                match h.as_ref().and_then(|h| h.status_code) {
                                                    Some(code) => {
                                                        format!("本地服务在线 · HTTP {code}")
                                                    }
                                                    None => "本地服务在线".to_owned(),
                                                },
                                            )
                                        })
                                    })
                                    .text_xs()
                                    .text_color(ui::muted_fg),
                                ),
                        )
                        .child(each(urls, String::clone, |url, _| {
                            ui::webview::loopback_app_webview(url.get_untracked())
                        }))
                },
            ))
            .child(when(
                move || !online.get() && !(probing.get() && health.with(Option::is_none)),
                move || {
                    let start_pid = start_pid.clone();
                    let reprobe = reprobe.clone();
                    view_notice("project-view-offline", move || {
                        SharedString::from(if health.with(Option::is_some) {
                            "本地服务未启动"
                        } else {
                            "尚未检测本地服务"
                        })
                    })
                    .child(
                        text(move || {
                            health.with(|h| {
                                SharedString::from(
                                    h.as_ref()
                                        .and_then(|h| h.detail.clone())
                                        .unwrap_or_else(|| "没有收到本地服务的响应".to_owned()),
                                )
                            })
                        })
                        .test_id("project-view-offline-detail")
                        .text_xs()
                        .text_color(ui::muted_fg),
                    )
                    .child(
                        text("本地回环服务仅在运行该服务的节点本机可访问")
                            .text_xs()
                            .text_color(ui::muted_fg),
                    )
                    .child(
                        view()
                            .flex_row()
                            .gap_2()
                            .child(when(
                                move || triggers.with(|t| t.1.is_some()),
                                move || {
                                    let pid = start_pid.clone();
                                    action_button(
                                        "project-view-start-btn",
                                        "启动服务",
                                        true,
                                        move || store.read(|app| app.is_unpaired()),
                                        move || {
                                            if let Some(t) =
                                                triggers.with_untracked(|t| t.1.clone())
                                            {
                                                fire_view_trigger(store, pid.clone(), t);
                                            }
                                        },
                                    )
                                },
                            ))
                            .child(action_button(
                                "project-view-reprobe-btn",
                                "重新检测",
                                false,
                                move || probing.get(),
                                reprobe,
                            )),
                    )
                },
            ))
    };

    view()
        .test_id("inspector-project-view")
        .flex_1()
        .min_h(px(0.0))
        .child(when(
            move || entry.with(Option::is_none),
            || empty_state("这个项目视图已不在项目配置中"),
        ))
        .child(when(
            move || entry.with(Option::is_some),
            move || {
                let html_area = html_area.clone();
                let loopback_area = loopback_area.clone();
                view().flex_1().min_h(px(0.0)).child(utility_bar()).child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        .p_4()
                        .child(when(move || is_html.get(), html_area))
                        .child(when(move || is_loopback.get(), loopback_area)),
                )
            },
        ))
}

// ---------------------------------------------------------------- Root Inspector Panel

/// Renders the right-hand contextual `活页` pane when `app.inspector.is_some()`.
pub(crate) fn inspector_panel(store: AppStore) -> impl IntoElement {
    inspector_panel_inner(store, false)
}

/// Renders the contextual `活页` pane as a full-screen mobile sheet with safe-area insets.
pub(crate) fn inspector_panel_mobile(store: AppStore) -> impl IntoElement {
    inspector_panel_inner(store, true)
}

fn inspector_panel_inner(store: AppStore, mobile: bool) -> impl IntoElement {
    let width_preset = computed(move || store.read(|app| app.inspector_width));
    let outbox_slot = computed(move || {
        store.read(|app| match &app.inspector {
            Some(InspectorState::Outbox(id)) => vec![id.clone()],
            _ => Vec::new(),
        })
    });
    let approval_slot = computed(move || {
        store.read(|app| match &app.inspector {
            Some(InspectorState::Approval(id)) => vec![id.clone()],
            _ => Vec::new(),
        })
    });
    let is_artifact = computed(move || {
        store.read(|app| matches!(app.inspector, Some(InspectorState::ThreadArtifact(_))))
    });
    let event_slot = computed(move || {
        store.read(|app| match &app.inspector {
            Some(InspectorState::Event(ev)) => vec![ev.clone()],
            _ => Vec::new(),
        })
    });
    let kb_slot = computed(move || {
        store.read(|app| match &app.inspector {
            Some(InspectorState::KbHit(hit)) => vec![hit.clone()],
            _ => Vec::new(),
        })
    });
    let project_view_slot = computed(move || {
        store.read(|app| match &app.inspector {
            Some(InspectorState::ProjectView {
                project_id,
                view_id,
            }) => vec![(project_id.clone(), view_id.clone())],
            _ => Vec::new(),
        })
    });
    let is_project_view = computed(move || project_view_slot.with(|s| !s.is_empty()));
    // `全宽`: the widest a dragged `活页` may go (`INSPECTOR_MAX_FRACTION` of the stage).
    let full_selected = computed(move || {
        let stage = store.stage_width.get();
        store.read(|app| {
            app.inspector_custom_width
                .is_some_and(|w| stage > 0.0 && w >= clamp_inspector_width(f32::MAX, stage) - 0.5)
        })
    });

    let custom_width = computed(move || store.read(|app| app.inspector_custom_width));
    let root = if mobile {
        view()
            .test_id("right-inspector")
            .flex_1()
            .w_full()
            .pt(move || safe_area().top)
            .pb(move || safe_area().bottom)
            .bg(ui::surface_bg)
    } else {
        view()
            .test_id("right-inspector")
            // Share of the stage, as the prototype's 55% / 70% presets, or the width it was dragged to.
            .w(move || -> Length {
                match custom_width.get() {
                    Some(w) => px(w).into(),
                    None => relative(width_preset.get().fraction()).into(),
                }
            })
            .flex_shrink_0()
            .min_w(px(INSPECTOR_MIN_WIDTH))
            .on_layout(move |b: &Bounds<Points>| {
                if store.inspector_width_px.get_untracked() != b.size.width.0 {
                    store.inspector_width_px.set(b.size.width.0);
                }
            })
            .border_l_1()
            .border_color(ui::border_color)
            .bg(ui::surface_bg)
    };
    root
        // Shared inspector header (`title` + `½` / `⅔` + `×`)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px_4()
                .py_2p5()
                .border_b_1()
                .border_color(ui::border_color)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(when(
                            move || mobile,
                            move || {
                                quiet_button(
                                    "mobile-inspector-back-btn",
                                    "← 返回",
                                    || false,
                                    || false,
                                    move || store.close_inspector(),
                                )
                            },
                        ))
                        .child(
                            text(move || {
                                store.read(|app| match &app.inspector {
                                    Some(InspectorState::Outbox(_)) => {
                                        SharedString::from("发件箱核对")
                                    }
                                    Some(InspectorState::Approval(_)) => {
                                        SharedString::from("待你定夺")
                                    }
                                    Some(InspectorState::ThreadArtifact(
                                        ThreadArtifactTab::HtmlPreview { .. },
                                    )) => SharedString::from("HTML 产物预览"),
                                    Some(InspectorState::ThreadArtifact(
                                        ThreadArtifactTab::Diff,
                                    )) => SharedString::from("活页 · Diff"),
                                    Some(InspectorState::ThreadArtifact(
                                        ThreadArtifactTab::Progress,
                                    )) => SharedString::from("协作与进度"),
                                    Some(InspectorState::ThreadArtifact(
                                        ThreadArtifactTab::Files,
                                    )) => SharedString::from("活页 · 产物与文件"),
                                    Some(InspectorState::Event(_)) => {
                                        SharedString::from("事件原话与出处")
                                    }
                                    Some(InspectorState::KbHit(_)) => {
                                        SharedString::from("知识库 · 只读")
                                    }
                                    Some(InspectorState::ProjectView {
                                        project_id,
                                        view_id,
                                    }) => {
                                        let label = app
                                            .session
                                            .store
                                            .projects
                                            .get(project_id)
                                            .and_then(|p| p.views.iter().find(|v| v.id == *view_id))
                                            .map_or("项目视图", |v| v.title.as_str());
                                        SharedString::from(label.to_owned())
                                    }
                                    None => SharedString::from("活页"),
                                })
                            })
                            .test_id("inspector-title")
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::fg),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(when(
                            move || !is_artifact.get(),
                            move || {
                                quiet_button(
                                    "inspector-switch-files-btn",
                                    "产物与文件",
                                    || false,
                                    || false,
                                    move || store.open_files_inspector(),
                                )
                            },
                        ))
                        .child(when(
                            move || !mobile,
                            move || {
                                view()
                                    .flex_row()
                                    .items_center()
                                    .p(px(2.0))
                                    .gap(px(2.0))
                                    .rounded(ui::radius)
                                    .bg(ui::muted_bg)
                                    .child(quiet_button(
                                        "inspector-width-half",
                                        InspectorWidthPreset::Half.label(),
                                        move || {
                                            store.read(|app| {
                                                app.inspector_preset_selected(
                                                    InspectorWidthPreset::Half,
                                                )
                                            })
                                        },
                                        || false,
                                        move || {
                                            store.set_inspector_width(InspectorWidthPreset::Half)
                                        },
                                    ))
                                    .child(quiet_button(
                                        "inspector-width-wide",
                                        InspectorWidthPreset::TwoThirds.label(),
                                        move || {
                                            store.read(|app| {
                                                app.inspector_preset_selected(
                                                    InspectorWidthPreset::TwoThirds,
                                                )
                                            })
                                        },
                                        || false,
                                        move || {
                                            store.set_inspector_width(
                                                InspectorWidthPreset::TwoThirds,
                                            );
                                        },
                                    ))
                                    .child(when(
                                        move || is_project_view.get(),
                                        move || {
                                            quiet_button(
                                                "inspector-width-full",
                                                "全宽",
                                                move || full_selected.get(),
                                                || false,
                                                move || store.set_inspector_custom_width(f32::MAX),
                                            )
                                        },
                                    ))
                            },
                        ))
                        .child(when(
                            move || !mobile,
                            move || {
                                icon_button(
                                    "inspector-close-btn",
                                    Icon::Close,
                                    "收起活页（⌘\\）",
                                    || false,
                                    || false,
                                    move || store.close_inspector(),
                                )
                            },
                        )),
                ),
        )
        // Mode 1: Outbox (keyed by OutboxId so switching items remounts cleanly)
        .child(each(
            outbox_slot,
            |id: &OutboxId| id.0.clone(),
            move |id_sig, _| outbox_inspector_body(store, id_sig.get_untracked()),
        ))
        // Mode 2: Approval (keyed by ApprovalId)
        .child(each(
            approval_slot,
            |id: &ApprovalId| id.0.clone(),
            move |id_sig, _| approval_inspector_body(store, id_sig.get_untracked()),
        ))
        // Mode 3: ThreadArtifact (HTML / Diff / Progress)
        .child(when(
            move || is_artifact.get(),
            move || thread_artifact_inspector_body(store),
        ))
        // Mode 4: Event evidence (keyed by event id)
        .child(each(
            event_slot,
            |ev: &ProjectEventView| ev.id.clone(),
            move |ev_sig, _| event_inspector_body(store, ev_sig),
        ))
        // Mode 5: KB hit (keyed by artifact id + heading)
        .child(each(
            kb_slot,
            |hit: &KbHitView| format!("{}#{}", hit.artifact_id, hit.heading),
            move |hit_sig, _| kb_hit_inspector_body(store, hit_sig),
        ))
        // Mode 6: Declared project view (keyed by project + view id)
        .child(each(
            project_view_slot,
            |(p, v): &(ProjectId, String)| format!("{}#{v}", p.0),
            move |slot, _| {
                let (project_id, view_id) = slot.get_untracked();
                project_view_inspector_body(store, project_id, view_id)
            },
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::element::desktop::window as app_window;
    use nsh_engine::{EngineConfig, Points, Root, Size};
    use nsh_testing::Headless;
    use ut_protocol::api::views::ProjectViewHealthView;

    #[component]
    fn DeferredOutbox() -> impl IntoElement {
        app_window().id("main").title("UnTread").content(|| {
            let mut state = DesktopAppState::new_connected_demo();
            state.open_outbox_inspector(OutboxId::from("ob_harbor_vendor_2"));
            state
                .session
                .transport
                .fake_mut()
                .unwrap()
                .set_deferred(true);
            let store = AppStore::from_state(state);
            view()
                .flex_1()
                .child(inspector_panel_mobile(store))
                .child(action_button(
                    "deliver",
                    "处理下一批回执",
                    false,
                    || false,
                    move || {
                        store.mutate(|app| {
                            app.session.transport.fake_mut().unwrap().deliver_all();
                            app.poll_events();
                        });
                    },
                ))
        })
    }

    const HARBOR: &str = "proj-harbor-roster";

    fn harbor_view(state: &mut DesktopAppState, view_id: &str) -> ProjectId {
        let pid = ProjectId::from(HARBOR);
        state.inspector = Some(InspectorState::ProjectView {
            project_id: pid.clone(),
            view_id: view_id.to_owned(),
        });
        pid
    }

    fn offline_health(pid: &ProjectId, view_id: &str) -> ProjectViewHealthView {
        ProjectViewHealthView {
            project_id: pid.clone(),
            view_id: view_id.to_owned(),
            url: "http://127.0.0.1:18765".to_owned(),
            online: false,
            status_code: None,
            detail: Some("连接被拒绝（演示）".to_owned()),
            checked_at: 0,
        }
    }

    /// A `loopback_app` whose last probe found it down.
    #[component]
    fn OfflineLoopbackView() -> impl IntoElement {
        app_window().id("main").title("UnTread").content(|| {
            let mut state = DesktopAppState::new_connected_demo();
            let pid = harbor_view(&mut state, "ops_console");
            state.project_view_health.insert(
                (pid.clone(), "ops_console".to_owned()),
                offline_health(&pid, "ops_console"),
            );
            view()
                .flex_1()
                .child(inspector_panel_mobile(AppStore::from_state(state)))
        })
    }

    /// A `loopback_app` whose declared target is not a loopback address.
    #[component]
    fn RemoteTargetView() -> impl IntoElement {
        app_window().id("main").title("UnTread").content(|| {
            let mut state = DesktopAppState::new_connected_demo();
            let pid = harbor_view(&mut state, "ops_console");
            if let Some(v) = state
                .session
                .store
                .projects
                .get_mut(&pid)
                .and_then(|p| p.views.iter_mut().find(|v| v.id == "ops_console"))
            {
                v.target = "http://example.com:18765".to_owned();
            }
            let mut health = offline_health(&pid, "ops_console");
            health.online = true;
            health.status_code = Some(200);
            state
                .project_view_health
                .insert((pid, "ops_console".to_owned()), health);
            view()
                .flex_1()
                .child(inspector_panel_mobile(AppStore::from_state(state)))
        })
    }

    /// Puts `ob_harbor_vendor_2` at v2 with two revisions in `status`, open in the `活页`.
    fn outbox_with_history(status: OutboxStatus) -> AppStore {
        let mut state = DesktopAppState::new_connected_demo();
        let id = OutboxId::from("ob_harbor_vendor_2");
        if let Some(ob) = state.session.store.outbox.get_mut(&id) {
            let v1 = ob.revisions[0].clone();
            // Same body as v1 so the editor buffer the demo already seeded stays clean.
            ob.draft_version = 2;
            ob.status = status;
            ob.revisions = vec![
                OutboxRevisionView {
                    draft_version: 2,
                    text: ob.text.clone(),
                    content_hash: "h2".to_owned(),
                    by_kind: "agent".to_owned(),
                    ts: v1.ts + 60_000,
                },
                v1,
            ];
        }
        state.open_outbox_inspector(id);
        AppStore::from_state(state)
    }

    #[component]
    fn SentOutboxHistory() -> impl IntoElement {
        app_window().id("main").title("UnTread").content(|| {
            view()
                .flex_1()
                .child(inspector_panel_mobile(outbox_with_history(
                    OutboxStatus::Sent,
                )))
        })
    }

    #[component]
    fn AwaitingAuthOutboxHistory() -> impl IntoElement {
        app_window().id("main").title("UnTread").content(|| {
            view()
                .flex_1()
                .child(inspector_panel_mobile(outbox_with_history(
                    OutboxStatus::AwaitingAuth,
                )))
        })
    }

    fn start(root: Root) -> Headless {
        Headless::start(EngineConfig {
            viewport: Size::new(Points(500.0), Points(820.0)),
            ..EngineConfig::new(root)
        })
        .unwrap()
    }

    #[test]
    fn offline_loopback_offers_start_and_reprobe_then_mounts_when_online() -> Result<(), String> {
        let mut app = start(Root::of::<OfflineLoopbackView>());
        app.wait_for("id:project-view-offline >> text:本地服务未启动")?;
        app.wait_for("text:连接被拒绝（演示）")?;
        app.wait_for("text:本地回环服务仅在运行该服务的节点本机可访问")?;
        assert!(app.screen().enabled("id:project-view-start-btn")?);
        assert!(!app.screen().matches("id:inspector-loopback-webview")?);
        app.press("id:project-view-start-btn")?;
        // The demo hub answers the re-probe as online.
        app.press("id:project-view-reprobe-btn")?;
        app.wait_for("id:project-view-online")?;
        app.wait_for("id:inspector-loopback-webview")?;
        assert!(!app.screen().matches("id:project-view-offline")?);
        Ok(())
    }

    #[test]
    fn non_loopback_target_is_refused_instead_of_mounted() -> Result<(), String> {
        let mut app = start(Root::of::<RemoteTargetView>());
        app.wait_for("id:inspector-loopback-refused")?;
        app.wait_for("text:/^仅允许 127.0.0.1、localhost 或 \\[::1\\]：http:\\/\\/example.com/")?;
        assert!(!app.screen().matches("id:inspector-loopback-webview")?);
        assert!(!app.screen().enabled("id:project-view-browser-btn")?);
        Ok(())
    }

    #[test]
    fn sent_outbox_shows_history_without_restore() -> Result<(), String> {
        let mut app = start(Root::of::<SentOutboxHistory>());
        app.wait_for("id:outbox-revisions >> text:修订历史（2 版）")?;
        app.wait_for("id:outbox-rev-2 >> text:v2 · 当前")?;
        app.wait_for("id:outbox-rev-2 >> text:/^AI · /")?;
        app.wait_for("id:outbox-rev-1 >> text:v1")?;
        assert!(!app.screen().matches("id:outbox-restore-rev-1")?);
        assert!(!app.screen().matches("id:outbox-revisions-note")?);
        Ok(())
    }

    #[test]
    fn awaiting_auth_outbox_can_restore_an_older_revision() -> Result<(), String> {
        let mut app = start(Root::of::<AwaitingAuthOutboxHistory>());
        app.wait_for("id:outbox-rev-1")?;
        assert!(app.screen().enabled("id:outbox-restore-rev-1")?);
        assert!(!app.screen().matches("id:outbox-restore-rev-2")?);
        app.wait_for("id:outbox-revisions-note")?;
        Ok(())
    }

    #[test]
    fn revision_helpers_read_plainly() {
        assert_eq!(revision_editor_label("owner"), "我");
        assert_eq!(revision_editor_label("agent"), "AI");
        assert_eq!(revision_editor_label("patrol"), "AI 巡检");
        assert_eq!(revision_editor_label("hub"), "系统");
        assert_eq!(format_age(120_000, 0), "2 分钟前");
        assert_eq!(format_age(0, 10), "刚刚");
        assert_eq!(revision_preview("\n  第一行  \n第二行"), "第一行");
        assert_eq!(revision_preview(&"长".repeat(80)).chars().count(), 61);
        for s in [
            OutboxStatus::Sent,
            OutboxStatus::Sending,
            OutboxStatus::Rejected,
            OutboxStatus::Invalidated,
            OutboxStatus::Expired,
            OutboxStatus::Unknown,
        ] {
            assert!(!revision_restorable(s), "{s:?}");
        }
    }

    #[test]
    fn send_stays_disabled_through_preflight_and_approval() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(500.0), Points(820.0)),
            ..EngineConfig::new(Root::of::<DeferredOutbox>())
        })
        .unwrap();
        let send = "id:outbox-one-click-send";
        app.wait_for(send)?;
        app.press(send)?;
        for _ in 0..2 {
            app.wait_for("id:outbox-one-click-send >> text:正在发送…")?;
            assert!(!app.screen().enabled(send)?);
            app.press("id:deliver")?;
        }
        app.wait_for("text:/已批待发/")?;
        assert!(!app.screen().matches(send)?);
        Ok(())
    }
}
