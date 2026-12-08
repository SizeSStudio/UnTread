//! Project workbench view with 4 operational sections: 线程 / 状态 / 发件箱 / 动作 (12 §5.1).

use nsh_core::prelude::*;
use ut_client::app_state::{
    DesktopRoute, ProjectTab, format_action_node, format_channel, format_identity,
    format_outbox_status, format_thread_status,
};
use ut_protocol::api::views::{ActionView, OutboxView, SourceRead, ThreadView};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{action_button, empty_state, pill_badge, section_label, sidebar_row, tab_button},
    markdown::streaming_markdown_view,
};
use crate::views::main_chat::lane_conversation_view;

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
        .flex_row()
        .min_w(px(0.0))
        .child(
            view()
                .w(px(260.0))
                .border_r_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .p_3()
                .gap_2()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(section_label("项目线程"))
                        .child(action_button(
                            "new-thread-btn",
                            "+ 新线程",
                            false,
                            || false,
                            move || store.create_project_thread(),
                        )),
                )
                .child(scroll().flex_1().child(view().gap_1().child(each(
                    threads,
                    |t: &ThreadView| t.id.0.clone(),
                    move |thread, _| {
                        let lane = thread.get_untracked().id;
                        let lane_sel = lane.clone();
                        let lane_press = lane.clone();
                        let test_id = format!("thread-{}", lane.0);
                        sidebar_row(
                            &test_id,
                            move || {
                                thread.with(|t| {
                                    SharedString::from(
                                        t.title.clone().unwrap_or_else(|| t.id.0.clone()),
                                    )
                                })
                            },
                            move || {
                                thread.with(|t| {
                                    let status = format_thread_status(t.status);
                                    let agent = t
                                        .agent_override
                                        .as_ref()
                                        .map(|a| a.agent.0.as_str())
                                        .unwrap_or("默认");
                                    SharedString::from(format!("{status} · {agent}"))
                                })
                            },
                            move || store.read(|app| app.active_lane == lane_sel),
                            move || store.select_thread(lane_press.clone()),
                        )
                    },
                )))),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px_4()
                        .py_2()
                        .border_b_1()
                        .border_color(ui::border_color)
                        .child(
                            text(move || {
                                store.read(|app| {
                                    app.active_thread()
                                        .and_then(|t| t.title.clone())
                                        .map(SharedString::from)
                                        .unwrap_or_else(|| SharedString::from("未选择线程"))
                                })
                            })
                            .test_id("active-thread-title")
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::fg),
                        ),
                )
                .child(lane_conversation_view(store)),
        )
}

fn project_status_tab(store: AppStore) -> impl IntoElement {
    let sources = computed(move || {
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

    view()
        .flex_1()
        .min_w(px(0.0))
        .p_5()
        .gap_4()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    view()
                        .gap_1()
                        .child(
                            text("项目状态（只读 · 巡检生成）")
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                        )
                        .child(
                            text("待办留在项目事实源，此处仅汇总进展、卡点与待拍板")
                                .text_sm()
                                .text_color(ui::muted_fg),
                        ),
                )
                .child(action_button(
                    "patrol-now-btn",
                    "立即巡检",
                    true,
                    || false,
                    move || {
                        if let Some(pid) = store.read_untracked(|app| app.active_project_id()) {
                            store.trigger_patrol(pid);
                        }
                    },
                )),
        )
        .child(view().flex_row().flex_wrap().gap_2().child(each(
            sources,
            |s: &SourceRead| s.source.0.clone(),
            |src, _| {
                pill_badge(
                    move || {
                        src.with(|s| SharedString::from(format!("{} · {} 条", s.display, s.items)))
                    },
                    false,
                )
            },
        )))
        .child(
            scroll().flex_1().child(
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
                                    .and_then(|pid| app.session.store.status_pages.get(&pid))
                                    .map(|p| p.markdown.clone())
                                    .unwrap_or_else(|| {
                                        "尚未生成状态页，点击「立即巡检」。".to_owned()
                                    })
                            })
                        },
                        || false,
                    )),
            ),
        )
}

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
        view()
            .p_5()
            .gap_3()
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        text("项目发件箱")
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::fg),
                    )
                    .child(action_button(
                        "outbox-open-waiting-btn",
                        "去等你列表审批",
                        false,
                        || false,
                        move || store.open_waiting(),
                    )),
            )
            .child(when(
                move || items.with(|list| list.is_empty()),
                || empty_state("当前项目没有发件箱草稿"),
            ))
            .child(each(
                items,
                |o: &OutboxView| o.id.0.clone(),
                |ob, _| {
                    view()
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
                                .child(
                                    text(move || {
                                        ob.with(|o| {
                                            SharedString::from(format!(
                                                "{} · {} → {}",
                                                format_identity(o.identity),
                                                format_channel(o.channel),
                                                o.target.display
                                            ))
                                        })
                                    })
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::fg),
                                )
                                .child(pill_badge(
                                    move || {
                                        ob.with(|o| {
                                            SharedString::from(format_outbox_status(o.status))
                                        })
                                    },
                                    true,
                                )),
                        )
                        .child(
                            text(move || ob.with(|o| SharedString::from(o.text.clone())))
                                .text_base()
                                .text_color(ui::fg),
                        )
                },
            )),
    )
}

fn project_actions_tab(store: AppStore) -> impl IntoElement {
    let actions = computed(move || {
        store.read(|app| {
            app.active_project()
                .map(|p| p.actions.clone())
                .unwrap_or_default()
        })
    });

    scroll().flex_1().child(
        view()
            .p_5()
            .gap_3()
            .child(
                text("一键动作（来自 ut-project.yaml）")
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ui::fg),
            )
            .child(when(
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
                        .p_4()
                        .gap_3()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::card_bg)
                        .child(
                            text("该动作配置了 confirm: true，确认在目标节点执行？")
                                .test_id("action-confirm-prompt")
                                .text_base()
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
            ))
            .child(when(
                move || actions.with(|list| list.is_empty()),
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
                                .gap_1()
                                .child(
                                    text(move || act.with(|a| SharedString::from(a.title.clone())))
                                        .text_base()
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
                                    .text_sm()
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
    )
}

/// Renders the active project workbench header + 4-tab body.
pub(crate) fn project_workbench_view(store: AppStore) -> impl IntoElement {
    let active_tab = computed(move || {
        store.read(|app| match app.route {
            DesktopRoute::Project { tab, .. } => tab,
            _ => ProjectTab::Threads,
        })
    });

    view()
        .flex_1()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px_5()
                .py_3()
                .gap_4()
                .border_b_1()
                .border_color(ui::border_color)
                .child(
                    view()
                        .gap_1()
                        .child(
                            text(move || {
                                store.read(|app| {
                                    app.active_project()
                                        .map(|p| SharedString::from(p.name.clone()))
                                        .unwrap_or_else(|| SharedString::from("项目"))
                                })
                            })
                            .test_id("route-title")
                            .text_xl()
                            .font_weight(FontWeight::BOLD)
                            .text_color(ui::fg),
                        )
                        .child(
                            text(move || {
                                store.read(|app| {
                                    app.active_project()
                                        .and_then(|p| p.dirs.first())
                                        .map(|d| SharedString::from(d.path.clone()))
                                        .unwrap_or_default()
                                })
                            })
                            .text_xs()
                            .text_color(ui::muted_fg),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .gap_2()
                        .child(tab_button(
                            ProjectTab::Threads.test_id(),
                            ProjectTab::Threads.label(),
                            move || active_tab.get() == ProjectTab::Threads,
                            move || store.select_project_tab(ProjectTab::Threads),
                        ))
                        .child(tab_button(
                            ProjectTab::Status.test_id(),
                            ProjectTab::Status.label(),
                            move || active_tab.get() == ProjectTab::Status,
                            move || store.select_project_tab(ProjectTab::Status),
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
                        )),
                ),
        )
        .child(when(
            move || active_tab.get() == ProjectTab::Threads,
            move || project_threads_tab(store),
        ))
        .child(when(
            move || active_tab.get() == ProjectTab::Status,
            move || project_status_tab(store),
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
