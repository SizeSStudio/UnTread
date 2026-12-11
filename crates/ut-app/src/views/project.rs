//! Project single-column narrative dossier + operational tabs (`档案 | 线程 | 发件箱 | 动作`,
//! Direction A v8, 12 §5.1, D26).

use nsh_core::prelude::*;
use ut_client::app_state::{
    DesktopRoute, InspectorState, ProjectTab, UNGROUPED_PROJECT_LABEL, format_action_node,
    format_channel, format_identity, format_outbox_status, format_patrol_status,
    format_thread_status,
};
use ut_protocol::api::views::{
    ActionView, Identity, OutboxStatus, OutboxView, PreflightCheck, ProjectDirView, SourceRead,
    SourceView, ThreadView,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        action_button, chip_button, clickable_row, empty_state, ime_input_field, pill_badge,
        quiet_button, section_label, status_dot, tab_button, text_field,
    },
    markdown::streaming_markdown_view,
};
use crate::views::thread::thread_workspace_view;

// ---------------------------------------------------------------- Confirm banner shared across dossier & actions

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
                .p_3()
                .gap_2()
                .rounded(ui::radius)
                .border_1()
                .border_color(ui::status_pending_color)
                .bg(ui::status_pending_soft)
                .child(
                    text("该动作配置了 confirm: true，确认在目标节点执行？")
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

// ---------------------------------------------------------------- Default View: Single-column Narrative Dossier (`档案`)

fn project_dossier_view(store: AppStore) -> impl IntoElement {
    let dispatch_draft = signal(String::new());

    let dirs = computed(move || {
        store.read(|app| {
            app.active_project()
                .map(|p| p.dirs.clone())
                .unwrap_or_default()
        })
    });
    let external_sources = computed(move || {
        store.read(|app| {
            app.active_project()
                .map(|p| p.sources.clone())
                .unwrap_or_default()
        })
    });
    let sources_read = computed(move || {
        store.read(|app| {
            let Some(pid) = app.active_project_id() else {
                return Vec::new();
            };
            app.session
                .store
                .status_pages
                .get(&pid)
                .map(|p| p.sources_read.clone())
                .unwrap_or_default()
        })
    });
    let has_status_page = computed(move || {
        store.read(|app| {
            app.active_project_id()
                .is_some_and(|pid| app.session.store.status_pages.contains_key(&pid))
        })
    });
    let pending_outbox = computed(move || {
        store.read(|app| {
            let Some(pid) = app.active_project_id() else {
                return Vec::new();
            };
            app.session
                .store
                .outbox_for_project(&pid)
                .into_iter()
                .filter(|o| {
                    matches!(
                        o.status,
                        OutboxStatus::QueuedUnsent
                            | OutboxStatus::Approved
                            | OutboxStatus::AwaitingAuth
                            | OutboxStatus::Failed
                            | OutboxStatus::Unknown
                    )
                })
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let actions = computed(move || {
        store.read(|app| {
            app.active_project()
                .map(|p| p.actions.clone())
                .unwrap_or_default()
        })
    });

    view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .child(
            scroll().flex_1().child(
                view().w_full().items_center().px_6().py_6().child(
                    view()
                        .w_full()
                        .max_w(px(840.0))
                        .gap_6()
                        // 1. Project metadata, directories & external sources
                        .child(
                            view()
                                .gap_2()
                                .pb_4()
                                .border_b_1()
                                .border_color(ui::border_color)
                                .child(
                                    text(move || {
                                        store.read(|app| {
                                            let Some(p) = app.active_project() else {
                                                return SharedString::default();
                                            };
                                            let patrol = format_patrol_status(p.patrol.status);
                                            let sum = p.patrol.summary.as_deref().unwrap_or("");
                                            if sum.is_empty() {
                                                SharedString::from(format!("巡检{patrol}"))
                                            } else {
                                                SharedString::from(format!("巡检{patrol} · {sum}"))
                                            }
                                        })
                                    })
                                    .text_sm()
                                    .text_color(ui::muted_fg),
                                )
                                .child(
                                    view().flex_row().flex_wrap().gap_1p5().child(each(
                                        dirs,
                                        |d: &ProjectDirView| d.path.clone(),
                                        |dir_sig, _| {
                                            pill_badge(
                                                move || {
                                                    dir_sig.with(|d| {
                                                        SharedString::from(d.path.clone())
                                                    })
                                                },
                                                false,
                                            )
                                        },
                                    )),
                                )
                                .child(when(
                                    move || {
                                        external_sources.with(|s| !s.is_empty())
                                            || sources_read.with(|s| !s.is_empty())
                                    },
                                    move || {
                                        view()
                                            .flex_row()
                                            .flex_wrap()
                                            .gap_1p5()
                                            .child(each(
                                                sources_read,
                                                |s: &SourceRead| s.source.0.clone(),
                                                |src, _| {
                                                    pill_badge(
                                                        move || {
                                                            src.with(|s| {
                                                                SharedString::from(format!(
                                                                    "{} · {} 条",
                                                                    s.display, s.items
                                                                ))
                                                            })
                                                        },
                                                        false,
                                                    )
                                                },
                                            ))
                                            .child(when(
                                                move || sources_read.with(Vec::is_empty),
                                                move || {
                                                    view().flex_row().flex_wrap().gap_1p5().child(
                                                        each(
                                                            external_sources,
                                                            |s: &SourceView| s.id.0.clone(),
                                                            |src, _| {
                                                                pill_badge(
                                                                    move || {
                                                                        src.with(|s| {
                                                                            SharedString::from(
                                                                                format!(
                                                                                    "{} · {}",
                                                                                    s.kind,
                                                                                    s.display
                                                                                ),
                                                                            )
                                                                        })
                                                                    },
                                                                    false,
                                                                )
                                                            },
                                                        ),
                                                    )
                                                },
                                            ))
                                    },
                                )),
                        )
                        // 2. Current Verdict (`现状判断` — patrol markdown)
                        .child(
                            view()
                                .gap_3()
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            text("现状判断")
                                                .text_base()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ui::fg),
                                        )
                                        .child(
                                            text("巡检生成 · 只读")
                                                .text_xs()
                                                .text_color(ui::muted_fg),
                                        ),
                                )
                                .child(when(
                                    move || has_status_page.get(),
                                    move || {
                                        view()
                                            .p_4()
                                            .rounded(ui::radius)
                                            .border_1()
                                            .border_color(ui::border_color)
                                            .bg(ui::card_bg)
                                            .child(streaming_markdown_view(
                                                move || {
                                                    store.read(|app| {
                                                        app.active_project_id()
                                                            .and_then(|pid| {
                                                                app.session
                                                                    .store
                                                                    .status_pages
                                                                    .get(&pid)
                                                            })
                                                            .map(|p| p.markdown.clone())
                                                            .unwrap_or_default()
                                                    })
                                                },
                                                || false,
                                            ))
                                    },
                                ))
                                .child(when(
                                    move || !has_status_page.get(),
                                    move || {
                                        view()
                                            .p_5()
                                            .gap_3()
                                            .items_start()
                                            .rounded(ui::radius)
                                            .border_1()
                                            .border_color(ui::border_color)
                                            .bg(ui::card_bg)
                                            .child(
                                                text("尚未生成项目巡检现状页")
                                                    .text_sm()
                                                    .text_color(ui::muted_fg),
                                            )
                                            .child(action_button(
                                                "dossier-empty-patrol-btn",
                                                "立即巡检",
                                                true,
                                                || false,
                                                move || {
                                                    if let Some(pid) = store.read_untracked(|app| {
                                                        app.active_project_id()
                                                    }) {
                                                        store.trigger_patrol(pid);
                                                    }
                                                },
                                            ))
                                    },
                                )),
                        )
                        // 3. Pending Outbox Strips (click to review & send in right `活页`)
                        .child(when(
                            move || pending_outbox.with(|list| !list.is_empty()),
                            move || {
                                view()
                                    .gap_2p5()
                                    .child(
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                text("待批外发")
                                                    .text_base()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ui::fg),
                                            )
                                            .child(
                                                text("点击在右侧活页核对并发出")
                                                    .text_xs()
                                                    .text_color(ui::muted_fg),
                                            ),
                                    )
                                    .child(
                                        view()
                                            .rounded(ui::radius)
                                            .border_1()
                                            .border_color(ui::border_color)
                                            .overflow_hidden()
                                            .child(each(
                                                pending_outbox,
                                                |o: &OutboxView| o.id.0.clone(),
                                                move |ob_sig, _| {
                                                    let id = ob_sig.get_untracked().id;
                                                    let id_sel = id.clone();
                                                    let id_press = id.clone();
                                                    let tid = format!("dossier-outbox-{}", id.0);

                                                    clickable_row(
                                                        &tid,
                                                        move || {
                                                            store.read(|app| {
                                                                matches!(
                                                                    &app.inspector,
                                                                    Some(InspectorState::Outbox(x))
                                                                        if x == &id_sel
                                                                )
                                                            })
                                                        },
                                                        move || {
                                                            store.open_outbox_inspector(
                                                                id_press.clone(),
                                                            )
                                                        },
                                                        view()
                                                            .flex_row()
                                                            .items_center()
                                                            .justify_between()
                                                            .px_3()
                                                            .py_2p5()
                                                            .gap_3()
                                                            .border_b_1()
                                                            .border_color(ui::border_color)
                                                            .child(
                                                                view()
                                                                    .flex_row()
                                                                    .items_center()
                                                                    .gap_2()
                                                                    .flex_1()
                                                                    .min_w(px(0.0))
                                                                    .child(status_dot(move || {
                                                                        ob_sig.with(|o| {
                                                                            if matches!(
                                                                                o.status,
                                                                                OutboxStatus::Failed
                                                                                    | OutboxStatus::Unknown
                                                                            ) {
                                                                                ui::status_danger_color()
                                                                            } else if o.identity
                                                                                == Identity::Owner
                                                                            {
                                                                                ui::status_pending_color()
                                                                            } else {
                                                                                ui::muted_fg()
                                                                            }
                                                                        })
                                                                    }))
                                                                    .child(
                                                                        view()
                                                                            .flex_1()
                                                                            .min_w(px(0.0))
                                                                            .child(
                                                                                text(move || {
                                                                                    ob_sig.with(|o| {
                                                                                        SharedString::from(format!(
                                                                                            "{} · {} → {}",
                                                                                            format_identity(o.identity),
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
                                                                                        SharedString::from(format!(
                                                                                            "{} · v{} · {}",
                                                                                            format_outbox_status(o.status),
                                                                                            o.draft_version,
                                                                                            o.text
                                                                                        ))
                                                                                    })
                                                                                })
                                                                                .text_xs()
                                                                                .number_of_lines(1)
                                                                                .text_color(ui::muted_fg),
                                                                            ),
                                                                    ),
                                                            )
                                                            .child(
                                                                text("核对并发出 →")
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(ui::muted_fg),
                                                            ),
                                                    )
                                                },
                                            )),
                                    )
                            },
                        ))
                        // 4. One-click Actions Strip (`一键动作`)
                        .child(when(
                            move || actions.with(|list| !list.is_empty()),
                            move || {
                                view()
                                    .gap_2p5()
                                    .child(
                                        text("一键动作")
                                            .text_base()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ui::fg),
                                    )
                                    .child(action_confirm_banner(store))
                                    .child(view().flex_row().flex_wrap().gap_2().child(each(
                                        actions,
                                        |a: &ActionView| a.id.0.clone(),
                                        move |act, _| {
                                            let act_id = act.get_untracked().id;
                                            let btn_id = format!("dossier-action-{}", act_id.0);
                                            action_button(
                                                &btn_id,
                                                move || {
                                                    act.with(|a| {
                                                        if a.confirm {
                                                            SharedString::from(format!(
                                                                "▶ {}（需确认）",
                                                                a.title
                                                            ))
                                                        } else {
                                                            SharedString::from(format!(
                                                                "▶ {}",
                                                                a.title
                                                            ))
                                                        }
                                                    })
                                                },
                                                false,
                                                move || store.read(|app| app.is_unpaired()),
                                                move || {
                                                    if let Some(pid) = store.read_untracked(|app| {
                                                        app.active_project_id()
                                                    }) {
                                                        store.request_action(pid, act_id.clone());
                                                    }
                                                },
                                            )
                                        },
                                    )))
                            },
                        )),
                ),
            ),
        )
        // 5. Lightweight bottom "派活开线程" quick-dispatch composer
        .child(
            view()
                .px_6()
                .py_3()
                .border_t_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .items_center()
                .child(
                    view()
                        .w_full()
                        .max_w(px(840.0))
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(ime_input_field(
                            "dossier-dispatch-input",
                            "派活开线程：输入一句话，回车直接新建项目线程并发送…",
                            move || store.read(|app| app.is_unpaired()),
                            move || dispatch_draft.get(),
                            move |v| dispatch_draft.set(v.to_owned()),
                            move |v| {
                                let prompt = v.trim().to_owned();
                                if !prompt.is_empty() {
                                    dispatch_draft.set(String::new());
                                    store.dispatch_project_thread(prompt);
                                }
                            },
                        ))
                        .child(action_button(
                            "dossier-dispatch-btn",
                            "派活开线程",
                            true,
                            move || {
                                store.read(|app| app.is_unpaired())
                                    || dispatch_draft.with(|s| s.trim().is_empty())
                            },
                            move || {
                                let prompt = dispatch_draft.get_untracked();
                                if !prompt.trim().is_empty() {
                                    dispatch_draft.set(String::new());
                                    store.dispatch_project_thread(prompt);
                                }
                            },
                        )),
                ),
        )
}

// ---------------------------------------------------------------- Threads Tab (`线程`)

fn project_threads_tab(store: AppStore) -> impl IntoElement {
    let threads = computed(move || {
        store.read(|app| {
            let Some(pid) = app.active_project_id() else {
                return Vec::new();
            };
            app.session
                .store
                .threads_for_project(&pid)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    view()
        .flex_1()
        .min_w(px(0.0))
        // Compact project-thread switcher bar (sidebar also shows full tree)
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap_1p5()
                .px_4()
                .py_1p5()
                .border_b_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .child(section_label("项目线程"))
                .child(each(
                    threads,
                    |t: &ThreadView| t.id.0.clone(),
                    move |thread, _| {
                        let lane = thread.get_untracked().id;
                        let lane_sel = lane.clone();
                        let lane_press = lane.clone();
                        let test_id = format!("thread-{}", lane.0);
                        tab_button(
                            &test_id,
                            move || {
                                thread.with(|t| {
                                    let title = t.title.clone().unwrap_or_else(|| t.id.0.clone());
                                    let status = format_thread_status(t.status);
                                    SharedString::from(format!("{title} · {status}"))
                                })
                            },
                            move || store.read(|app| app.active_lane == lane_sel),
                            move || store.select_thread(lane_press.clone()),
                        )
                    },
                )),
        )
        .child(thread_workspace_view(store))
}

// ---------------------------------------------------------------- Outbox Tab (`发件箱`)

fn project_outbox_tab(store: AppStore) -> impl IntoElement {
    let items = computed(move || {
        store.read(|app| {
            let Some(pid) = app.active_project_id() else {
                return Vec::new();
            };
            app.session
                .store
                .outbox_for_project(&pid)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    scroll().flex_1().child(
        view().w_full().items_center().px_6().py_5().child(
            view()
                .w_full()
                .max_w(px(840.0))
                .gap_3()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            text("项目发件箱")
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                        )
                        .child(quiet_button(
                            "outbox-open-waiting-btn",
                            "回到今日定夺",
                            || false,
                            || false,
                            move || store.open_today(),
                        )),
                )
                .child(when(
                    move || items.with(Vec::is_empty),
                    || empty_state("当前项目没有发件箱草稿"),
                ))
                .child(each(
                    items,
                    |o: &OutboxView| o.id.0.clone(),
                    move |ob, _| {
                        let id = ob.get_untracked().id;
                        let id_insp = id.clone();
                        let id_val = id.clone();
                        let id_chg = id.clone();
                        let id_save = id.clone();
                        let id_pf = id.clone();
                        let id_retry = id.clone();
                        let id_appr = id.clone();
                        let id_appr_dis = id.clone();
                        let id_stale = id.clone();
                        let id_stale_msg = id.clone();
                        let id_sync = id.clone();
                        let id_dirty = id.clone();
                        let id_offline = id.clone();
                        let id_inflight = id.clone();
                        let id_failed = id.clone();
                        let id_retry_dis = id.clone();

                        let insp_test_id = format!("outbox-open-inspector-{}", id.0);
                        let edit_test_id = format!("outbox-edit-input-{}", id.0);
                        let save_test_id = format!("outbox-save-{}", id.0);
                        let pf_test_id = format!("outbox-preflight-{}", id.0);
                        let appr_test_id = format!("outbox-approve-{}", id.0);
                        let retry_test_id = format!("outbox-retry-{}", id.0);
                        let dismiss_test_id = format!("outbox-dismiss-failed-{}", id.0);
                        let sync_test_id = format!("outbox-sync-latest-{}", id.0);

                        let checks = computed(move || {
                            ob.with(|o| {
                                o.preflight
                                    .as_ref()
                                    .map(|p| p.checks.clone())
                                    .unwrap_or_default()
                            })
                        });
                        let is_editable = move || {
                            ob.with(|o| {
                                matches!(
                                    o.status,
                                    OutboxStatus::QueuedUnsent
                                        | OutboxStatus::Approved
                                        | OutboxStatus::Failed
                                )
                            })
                        };
                        let can_retry = move || {
                            ob.with(|o| ut_protocol::api::policy::outbox_retryable(o.status))
                        };
                        let is_unknown = move || ob.with(|o| o.status == OutboxStatus::Unknown);
                        let has_pending_approval = move || {
                            ob.with(|o| {
                                o.approval_id.is_some()
                                    && matches!(o.status, OutboxStatus::QueuedUnsent)
                            })
                        };
                        let is_stale =
                            computed(move || store.read(|app| app.outbox_is_stale(&id_stale)));
                        let has_unsaved = computed(move || {
                            store.read(|app| app.outbox_has_unsaved_edits(&id_dirty))
                        });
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
                        let failed_write = computed(move || {
                            store.read(|app| app.failed_or_unknown_write_for_outbox(&id_failed))
                        });

                        view()
                            .p_4()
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
                                    .flex_wrap()
                                    .gap_2()
                                    .child(
                                        text(move || {
                                            ob.with(|o| {
                                                let short_hash =
                                                    &o.content_hash[..o.content_hash.len().min(8)];
                                                SharedString::from(format!(
                                                    "{} · {} → {} · v{} · 锁 #{short_hash}",
                                                    format_identity(o.identity),
                                                    format_channel(o.channel),
                                                    o.target.display,
                                                    o.draft_version
                                                ))
                                            })
                                        })
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ui::fg),
                                    )
                                    .child(
                                        view()
                                            .flex_row()
                                            .items_center()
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
                                                    let dtid = dismiss_test_id.clone();
                                                    view()
                                                        .flex_row()
                                                        .items_center()
                                                        .gap_1()
                                                        .child(pill_badge(
                                                            move || {
                                                                failed_write.with(|fw| match fw {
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
                                                                    None => SharedString::default(),
                                                                })
                                                            },
                                                            true,
                                                        ))
                                                        .child(quiet_button(
                                                            &dtid,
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
                                            ))
                                            .child(pill_badge(
                                                move || {
                                                    ob.with(|o| {
                                                        SharedString::from(format_outbox_status(
                                                            o.status,
                                                        ))
                                                    })
                                                },
                                                false,
                                            ))
                                            .child(quiet_button(
                                                &insp_test_id,
                                                "活页核对 →",
                                                || false,
                                                || false,
                                                move || {
                                                    store.open_outbox_inspector(id_insp.clone())
                                                },
                                            )),
                                    ),
                            )
                            .child(when(
                                move || is_stale.get(),
                                move || {
                                    let imsg = id_stale_msg.clone();
                                    let isync = id_sync.clone();
                                    let stid = sync_test_id.clone();
                                    view()
                                        .p_3()
                                        .gap_2()
                                        .rounded(ui::radius)
                                        .border_1()
                                        .border_color(ui::status_pending_color)
                                        .bg(ui::status_pending_soft)
                                        .child(
                                            text(move || {
                                                store.read(|app| {
                                                    let viewed = app
                                                        .outbox_rendered_version(&imsg)
                                                        .unwrap_or(0);
                                                    let latest_v = app
                                                        .session
                                                        .store
                                                        .outbox
                                                        .get(&imsg)
                                                        .map(|o| o.draft_version)
                                                        .unwrap_or(viewed);
                                                    SharedString::from(format!(
                                                        "草稿已被外部更新至 v{latest_v}（当前显示 v{viewed}），请先同步并重新确认后再批准"
                                                    ))
                                                })
                                            })
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ui::fg),
                                        )
                                        .child(action_button(
                                            &stid,
                                            "查看并同步最新版",
                                            true,
                                            || false,
                                            move || store.sync_outbox_to_latest(isync.clone()),
                                        ))
                                },
                            ))
                            .child(when(
                                is_unknown,
                                || {
                                    text("可能已发出：发件结果不明，重试前请先核实对方是否已收到")
                                        .text_xs()
                                        .text_color(ui::status_danger_color)
                                },
                            ))
                            .child(when(
                                move || has_unsaved.get() && !is_stale.get(),
                                || {
                                    text("编辑框有未保存改动，请先「保存改稿」后再批准或重试")
                                        .text_xs()
                                        .text_color(ui::muted_fg)
                                },
                            ))
                            .child(when(is_editable, move || {
                                let iv = id_val.clone();
                                let ic = id_chg.clone();
                                text_field(
                                    &edit_test_id,
                                    "编辑外发草稿…",
                                    true,
                                    move || store.read(|app| app.outbox_draft_text(&iv)),
                                    move |v| store.set_outbox_draft(ic.clone(), v.to_owned()),
                                )
                            }))
                            .child(when(
                                move || !is_editable(),
                                move || {
                                    text(move || ob.with(|o| SharedString::from(o.text.clone())))
                                        .text_sm()
                                        .text_color(ui::fg)
                                },
                            ))
                            .child(when(
                                move || ob.with(|o| o.error.is_some()),
                                move || {
                                    text(move || {
                                        ob.with(|o| {
                                            o.error
                                                .as_ref()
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
                            ))
                            .child(
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(when(is_editable, move || {
                                        let isv = id_save.clone();
                                        let ipf = id_pf.clone();
                                        view()
                                            .flex_row()
                                            .gap_2()
                                            .child(action_button(
                                                &save_test_id,
                                                "保存改稿",
                                                false,
                                                || false,
                                                move || store.save_outbox_edit(isv.clone()),
                                            ))
                                            .child(action_button(
                                                &pf_test_id,
                                                "预检",
                                                false,
                                                || false,
                                                move || store.run_outbox_preflight(ipf.clone()),
                                            ))
                                    }))
                                    .child(when(has_pending_approval, move || {
                                        let iap = id_appr.clone();
                                        let idis = id_appr_dis.clone();
                                        action_button(
                                            &appr_test_id,
                                            "批准发送",
                                            true,
                                            move || {
                                                !store.read(|app| app.can_approve_outbox(&idis))
                                            },
                                            move || store.approve_outbox(iap.clone()),
                                        )
                                    }))
                                    .child(when(can_retry, move || {
                                        let ir = id_retry.clone();
                                        let ird = id_retry_dis.clone();
                                        action_button(
                                            &retry_test_id,
                                            move || {
                                                if is_unknown() {
                                                    "重试发送（可能已发出）"
                                                } else {
                                                    "重试发送"
                                                }
                                            },
                                            false,
                                            move || !store.read(|app| app.can_retry_outbox(&ird)),
                                            move || store.retry_outbox(ir.clone()),
                                        )
                                    })),
                            )
                    },
                )),
        ),
    )
}

// ---------------------------------------------------------------- Actions Tab (`动作`)

fn project_actions_tab(store: AppStore) -> impl IntoElement {
    let actions = computed(move || {
        store.read(|app| {
            app.active_project()
                .map(|p| p.actions.clone())
                .unwrap_or_default()
        })
    });

    scroll().flex_1().child(
        view().w_full().items_center().px_6().py_5().child(
            view()
                .w_full()
                .max_w(px(840.0))
                .gap_3()
                .child(
                    text("一键动作（来自 ut-project.yaml）")
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg),
                )
                .child(action_confirm_banner(store))
                .child(when(
                    move || actions.with(Vec::is_empty),
                    || empty_state("项目目录里未声明 actions（仍可在「线程」直接干活）"),
                ))
                .child(each(
                    actions,
                    |a: &ActionView| a.id.0.clone(),
                    move |act, _| {
                        let act_id = act.get_untracked().id;
                        let btn_id = format!("action-run-{}", act_id.0);
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .p_4()
                            .rounded(ui::radius)
                            .border_1()
                            .border_color(ui::border_color)
                            .bg(ui::card_bg)
                            .child(
                                view()
                                    .gap_0p5()
                                    .child(
                                        text(move || {
                                            act.with(|a| SharedString::from(a.title.clone()))
                                        })
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ui::fg),
                                    )
                                    .child(
                                        text(move || {
                                            act.with(|a| {
                                                let kind =
                                                    if a.agent { "Agent 动作" } else { "命令" };
                                                let confirm =
                                                    if a.confirm { " · 需确认" } else { "" };
                                                SharedString::from(format!(
                                                    "{kind} · {}{confirm}",
                                                    format_action_node(&a.node)
                                                ))
                                            })
                                        })
                                        .text_xs()
                                        .text_color(ui::muted_fg),
                                    ),
                            )
                            .child(action_button(
                                &btn_id,
                                "运行",
                                true,
                                || false,
                                move || {
                                    if let Some(pid) =
                                        store.read_untracked(|app| app.active_project_id())
                                    {
                                        store.request_action(pid, act_id.clone());
                                    }
                                },
                            ))
                    },
                )),
        ),
    )
}

// ---------------------------------------------------------------- Root Project View

/// Renders the active project header (breadcrumb + group editor + view switcher + patrol/new-thread)
/// and body (`档案` narrative dossier default, or `线程` / `发件箱` / `动作`).
pub(crate) fn project_workbench_view(store: AppStore) -> impl IntoElement {
    let active_tab = computed(move || {
        store.read(|app| match app.route {
            DesktopRoute::Project { tab, .. } => tab,
            _ => ProjectTab::Status,
        })
    });
    let editing_group = signal(false);
    let group_draft = signal(String::new());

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
                .py_2p5()
                .gap_3()
                .border_b_1()
                .border_color(ui::border_color)
                // Left: Breadcrumb `项目 / <name>` + group quick editor
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(text("项目 /").text_xs().text_color(ui::muted_fg))
                        .child(
                            text(move || {
                                store.read(|app| {
                                    app.active_project()
                                        .map(|p| SharedString::from(p.name.clone()))
                                        .unwrap_or_else(|| SharedString::from("项目"))
                                })
                            })
                            .test_id("route-title")
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(ui::fg),
                        )
                        .child(when(
                            move || !editing_group.get(),
                            move || {
                                chip_button(
                                    "project-group-toggle-btn",
                                    move || {
                                        store.read(|app| {
                                            let g = app
                                                .active_project()
                                                .and_then(|p| p.group.as_deref())
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                                .unwrap_or(UNGROUPED_PROJECT_LABEL);
                                            SharedString::from(format!("分组：{g}"))
                                        })
                                    },
                                    || false,
                                    move || {
                                        let cur = store.read_untracked(|app| {
                                            app.active_project()
                                                .and_then(|p| p.group.clone())
                                                .unwrap_or_default()
                                        });
                                        group_draft.set(cur);
                                        editing_group.set(true);
                                    },
                                )
                            },
                        ))
                        .child(when(
                            move || editing_group.get(),
                            move || {
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_1()
                                    .w(px(230.0))
                                    .child(ime_input_field(
                                        "project-group-input",
                                        "输入分组名（留空清除）",
                                        || false,
                                        move || group_draft.get(),
                                        move |v| group_draft.set(v.to_owned()),
                                        move |v| {
                                            if let Some(pid) =
                                                store.read_untracked(|app| app.active_project_id())
                                            {
                                                let trimmed = v.trim().to_owned();
                                                let next = (!trimmed.is_empty()).then_some(trimmed);
                                                store.set_project_group(pid, next);
                                            }
                                            editing_group.set(false);
                                        },
                                    ))
                                    .child(quiet_button(
                                        "project-group-save-btn",
                                        "保存",
                                        || false,
                                        || false,
                                        move || {
                                            if let Some(pid) =
                                                store.read_untracked(|app| app.active_project_id())
                                            {
                                                let trimmed =
                                                    group_draft.get_untracked().trim().to_owned();
                                                let next = (!trimmed.is_empty()).then_some(trimmed);
                                                store.set_project_group(pid, next);
                                            }
                                            editing_group.set(false);
                                        },
                                    ))
                                    .child(quiet_button(
                                        "project-group-cancel-btn",
                                        "×",
                                        || false,
                                        || false,
                                        move || editing_group.set(false),
                                    ))
                            },
                        )),
                )
                // Right: View switcher (`档案 | 线程 | 发件箱 | 动作`) + `巡检` + `+ 新线程`
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap_1p5()
                        .child(tab_button(
                            ProjectTab::Status.test_id(),
                            "档案",
                            move || active_tab.get() == ProjectTab::Status,
                            move || store.select_project_tab(ProjectTab::Status),
                        ))
                        .child(tab_button(
                            ProjectTab::Threads.test_id(),
                            ProjectTab::Threads.label(),
                            move || active_tab.get() == ProjectTab::Threads,
                            move || store.select_project_tab(ProjectTab::Threads),
                        ))
                        .child(tab_button(
                            ProjectTab::Outbox.test_id(),
                            ProjectTab::Outbox.label(),
                            move || active_tab.get() == ProjectTab::Outbox,
                            move || store.select_project_tab(ProjectTab::Outbox),
                        ))
                        .child(tab_button(
                            ProjectTab::Actions.test_id(),
                            ProjectTab::Actions.label(),
                            move || active_tab.get() == ProjectTab::Actions,
                            move || store.select_project_tab(ProjectTab::Actions),
                        ))
                        .child(quiet_button(
                            "patrol-now-btn",
                            "巡检",
                            || false,
                            move || store.read(|app| app.is_unpaired()),
                            move || {
                                if let Some(pid) =
                                    store.read_untracked(|app| app.active_project_id())
                                {
                                    store.trigger_patrol(pid);
                                }
                            },
                        ))
                        .child(quiet_button(
                            "new-thread-btn",
                            "+ 新线程",
                            || false,
                            move || store.read(|app| app.is_unpaired()),
                            move || store.create_project_thread(),
                        )),
                ),
        )
        .child(when(
            move || active_tab.get() == ProjectTab::Status,
            move || project_dossier_view(store),
        ))
        .child(when(
            move || active_tab.get() == ProjectTab::Threads,
            move || project_threads_tab(store),
        ))
        .child(when(
            move || active_tab.get() == ProjectTab::Outbox,
            move || project_outbox_tab(store),
        ))
        .child(when(
            move || active_tab.get() == ProjectTab::Actions,
            move || project_actions_tab(store),
        ))
}
