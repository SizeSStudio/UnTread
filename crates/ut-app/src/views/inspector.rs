//! On-demand right-hand contextual `活页` (Inspector) pane (12 §5.1, D26).
//!
//! Five modes sharing a quiet hairline frame with `½` (55%) / `⅔` (70%) width presets and close:
//! 1. `InspectorState::Outbox(outbox_id)` — letter-sheet draft editor, Feishu structured card
//!    preview, inline AI draft revision, live sha256 lock, and sticky bottom one-click send bar.
//! 2. `InspectorState::Approval(approval_id)` — approval / ask / glance / review cards with full
//!    optimistic-lock conflict & stale-banner protection.
//! 3. `InspectorState::ThreadArtifact(tab)` — native sandboxed `<WebView>` HTML preview (with
//!    system browser fallback), Split/Unified `DiffView`, and Progress record.
//! 4. `InspectorState::Event(event)` — read-only evidence card for a timeline / unassigned event
//!    (quote, source, jump to thread / outbox, follow up in a new thread).
//! 5. `InspectorState::KbHit(hit)` — read-only quote card for a `⌘K` `ut-kb` search hit.

use nsh_core::prelude::*;
use ut_client::app_state::{
    INSPECTOR_MIN_WIDTH, InspectorState, InspectorWidthPreset, ThreadArtifactTab, civil_from_days,
    event_distinct_summary, event_headline, format_channel, format_clock, format_event_category,
    format_event_source, format_identity, format_kb_engine, format_kb_freshness,
    format_kb_updated_at, format_outbox_status, local_day,
};
use ut_client::diff_parser::ParsedFileDiff;
use ut_client::workbench::DiffViewMode;
use ut_protocol::api::types::{ApprovalId, OutboxId, ProjectId};
use ut_protocol::api::views::{
    ChannelKind, FeishuCardAction, FeishuCardField, FeishuCardSpec, Identity, KbHitView,
    OutboxStatus, PreflightCheck, ProjectEventCategory, ProjectEventView,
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
use crate::views::waiting::approval_detail_card;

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
    let id_send_dis = outbox_id.clone();
    let id_reject = outbox_id.clone();
    let id_retry = outbox_id.clone();
    let id_retry_dis = outbox_id.clone();
    let id_offline = outbox_id.clone();
    let id_inflight = outbox_id.clone();
    let id_failed = outbox_id.clone();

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
                let id_send_dis = id_send_dis.clone();
                let id_save = id_save.clone();
                let id_pf = id_pf.clone();
                let id_reject = id_reject.clone();
                let id_retry = id_retry.clone();
                let id_retry_dis = id_retry_dis.clone();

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
                                                                    let short = &o.content_hash
                                                                        [..o.content_hash
                                                                            .len()
                                                                            .min(12)];
                                                                    SharedString::from(format!(
                                                                        "sha256 {short}"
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
                                                            "卡片元数据已锁入哈希"
                                                        } else {
                                                            "改稿后重算哈希"
                                                        }
                                                    })
                                                    .text_xs()
                                                    .text_color(ui::muted_fg),
                                                ),
                                        ),
                                )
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
                                                    move || ai_pending.get(),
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
                                                    move || ai_pending.get(),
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
                                                    move || ai_pending.get(),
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
                                                    move || ai_pending.get(),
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
                                                let short = &o.content_hash
                                                    [..o.content_hash.len().min(8)];
                                                SharedString::from(format!(
                                                    "哈希锁 #{short} · v{}",
                                                    o.draft_version
                                                ))
                                            })
                                        })
                                        .text_xs()
                                        .text_color(ui::muted_fg),
                                    )
                                    .child(
                                        text(move || {
                                            if has_unsaved.get() {
                                                "有未保存手改"
                                            } else {
                                                "点击即完成预检与哈希锁校验并发出"
                                            }
                                        })
                                        .text_xs()
                                        .text_color(ui::muted_fg),
                                    ),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(when(is_pending_send, move || {
                                        let isnd = id_send.clone();
                                        let isnd_dis = id_send_dis.clone();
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
                                                    ob_memo.with(|opt| match opt {
                                                        Some(o) if o.identity == Identity::Owner => {
                                                            SharedString::from("以我名义发出")
                                                        }
                                                        _ => SharedString::from("以机器人名义发出"),
                                                    })
                                                },
                                                true,
                                                move || {
                                                    store.read(|app| {
                                                        app.is_unpaired()
                                                            || app.outbox_is_stale(&isnd_dis)
                                                            || app
                                                                .outbox_ai_pending
                                                                .contains(&isnd_dis)
                                                            || app
                                                                .session
                                                                .store
                                                                .outbox
                                                                .get(&isnd_dis)
                                                                .and_then(|o| o.approval_id.as_ref())
                                                                .is_some_and(|aid| {
                                                                    app.is_approval_busy(aid)
                                                                })
                                                    })
                                                },
                                                move || store.one_click_send_outbox(isnd.clone()),
                                            ))
                                            .child(when(
                                                move || has_unsaved.get(),
                                                move || {
                                                    let isv_inner = isv.clone();
                                                    action_button(
                                                        "inspector-outbox-save-btn",
                                                        "保存手改",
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
                                            .child(quiet_button(
                                                "inspector-outbox-preflight-btn",
                                                "预检",
                                                || false,
                                                move || ai_pending.get(),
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
                                                        "保存手改",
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
                                                ai_pending.get()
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
                                                            "已锁定哈希发出，审计记录已回写发起线程",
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
                    "进度",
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
            move || {
                scroll().flex_1().child(
                    view()
                        .p_4()
                        .gap_3()
                        .child(section_label("进度记录（12 §4.7）"))
                        .child(
                            view()
                                .p_4()
                                .rounded(ui::radius)
                                .border_1()
                                .border_color(ui::border_color)
                                .bg(ui::card_bg)
                                .child(
                                    text(move || {
                                        store.read(|app| {
                                            let Some(p) = app
                                                .session
                                                .store
                                                .progress_by_lane
                                                .get(&app.active_lane)
                                            else {
                                                return SharedString::from("当前线程暂无进度记录");
                                            };
                                            SharedString::from(format!(
                                                "目标：{}\n已完成：{}\n下一步：{}\n约束：{}",
                                                p.goal, p.done, p.next, p.constraints
                                            ))
                                        })
                                    })
                                    .test_id("progress-summary")
                                    .text_sm()
                                    .text_color(ui::fg),
                                ),
                        ),
                )
            },
        ))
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
                    view()
                        .gap_1()
                        .child(section_label("内容摘要"))
                        .child(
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
                                    move || {
                                        event.with(|e| e.quote.clone().unwrap_or_default())
                                    },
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
                    view()
                        .gap_1p5()
                        .child(section_label("归属处理"))
                        .child(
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
                                                        MenuOption::new(
                                                            p.id.0.clone(),
                                                            p.name.clone(),
                                                        )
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
                                    "跳原线程",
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

fn kb_hit_inspector_body(store: AppStore, hit: KbHitView) -> impl IntoElement {
    let hit = signal(hit);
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
                        move || hit.with(|h| SharedString::from(h.domain.clone())),
                        false,
                    ))
                    .child(
                        text(move || {
                            hit.with(|h| {
                                SharedString::from(format!(
                                    "{} · 更新于 {}",
                                    h.kind,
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
                    text(move || hit.with(|h| SharedString::from(format!("§ {}", h.heading))))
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
                        app.kb_search_reply
                            .as_ref()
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
                                    )) => SharedString::from("活页 · 进度"),
                                    Some(InspectorState::ThreadArtifact(
                                        ThreadArtifactTab::Files,
                                    )) => SharedString::from("活页 · 产物与文件"),
                                    Some(InspectorState::Event(_)) => {
                                        SharedString::from("事件原话与出处")
                                    }
                                    Some(InspectorState::KbHit(_)) => {
                                        SharedString::from("知识库 · 只读")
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
                                            store
                                                .set_inspector_width(InspectorWidthPreset::TwoThirds);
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
            move |id_sig, _| {
                scroll().flex_1().child(
                    view()
                        .p_4()
                        .child(approval_detail_card(store, id_sig.get_untracked())),
                )
            },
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
            move |hit_sig, _| kb_hit_inspector_body(store, hit_sig.get_untracked()),
        ))
}
