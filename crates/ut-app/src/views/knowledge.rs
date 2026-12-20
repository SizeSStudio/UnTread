//! Knowledge Explorer. Keep the results in place while reading an excerpt in the inspector.

use nsh_core::prelude::*;
use ut_client::app_state::{
    InspectorState, KB_DOMAIN_FILTERS, KB_SEARCH_MIN_CHARS, format_kb_engine, format_kb_freshness,
    format_kb_updated_at,
};
use ut_protocol::api::views::KbHitView;

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        action_button, clickable_row, filter_pill, ime_input_field, pill_badge, section_heading,
    },
};

pub(super) fn source_label(hit: &KbHitView) -> String {
    let scope = hit.domain.split(':').next().unwrap_or_default();
    let domain = KB_DOMAIN_FILTERS
        .iter()
        .find(|(_, key)| *key == Some(scope))
        .map_or(
            match scope {
                "ops" => "运维",
                "feishu" | "feishu_chat" | "feishu_doc" => "飞书",
                "mail" | "email" | "email_label" => "邮件",
                "project" => "项目",
                other if other.is_empty() || other.contains('_') => "",
                other => other,
            },
            |(label, _)| *label,
        );
    let kind = match hit.kind.as_str() {
        "doc" | "document" => "文档",
        "mail" | "email" | "email_label" => "邮件",
        "feishu" | "feishu_chat" | "feishu_doc" => "飞书",
        "git" | "git_commit" => "Git",
        "sdlc_item" => "研发看板",
        "ticket" => "工单",
        "external_item" => "外部来源",
        other if other.is_empty() || other.contains('_') => "外部来源",
        other => other,
    };
    match (domain, kind) {
        ("", "") => "资料".into(),
        ("", k) => k.into(),
        (d, k) if k.is_empty() || d == k => d.into(),
        (d, k) => format!("{d} · {k}"),
    }
}

fn overview(store: AppStore) -> impl IntoElement {
    let stats = computed(move || {
        store.read(|app| {
            let Some(o) = &app.kb_overview else {
                return Vec::new();
            };
            let mut counts = vec![
                ("文档", o.documents),
                ("片段", o.chunks),
                ("事件", o.events),
                ("主题", o.entities),
            ];
            if o.capture_pending > 0 {
                counts.push(("待入库", o.capture_pending));
            }
            counts
        })
    });
    view()
        .gap_3()
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(
                    text("知识库")
                        .test_id("route-title")
                        .text_2xl()
                        .font_weight(FontWeight::BOLD)
                        .text_color(ui::fg),
                )
                .child(pill_badge(
                    move || {
                        store.read(|app| {
                            let info = app
                                .kb_explorer_reply
                                .as_ref()
                                .map(|r| (r.source.as_str(), &r.freshness, &r.last_updated_at))
                                .or_else(|| {
                                    app.kb_overview.as_ref().map(|o| {
                                        (o.engine.as_str(), &o.freshness, &o.last_updated_at)
                                    })
                                });
                            let Some((engine, freshness, updated)) = info else {
                                return SharedString::from("暂无同步信息");
                            };
                            let mut label = format!(
                                "{} · {}",
                                format_kb_engine(engine),
                                format_kb_freshness(freshness)
                            );
                            if let Some(ts) = updated.as_deref().filter(|ts| !ts.is_empty()) {
                                label.push_str(&format!(" · 更新于 {}", format_kb_updated_at(ts)));
                            }
                            SharedString::from(label)
                        })
                    },
                    false,
                )),
        )
        .child(
            view()
                .test_id("kb-overview")
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(each(
                    stats,
                    |(label, _)| *label,
                    |stat, _| {
                        pill_badge(
                            move || {
                                stat.with(|(label, n)| SharedString::from(format!("{label} {n}")))
                            },
                            false,
                        )
                    },
                )),
        )
}

fn search_controls(store: AppStore, draft: Signal<String>) -> impl IntoElement {
    view()
        .gap_2()
        .child(view().flex_row().items_center().child(ime_input_field(
            "knowledge-search-input",
            "搜索项目文档、邮件、Git 记录与历史决定（至少 2 个字）…",
            || false,
            move || draft.get(),
            move |v| {
                // Keep interior spaces while the controller trims the query sent to the hub.
                draft.set(v.to_owned());
                store.set_knowledge_query(v.to_owned());
            },
            move |v| store.set_knowledge_query(v.to_owned()),
        )))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap_1p5()
                .children(KB_DOMAIN_FILTERS.iter().map(move |&(label, domain)| {
                    filter_pill(
                        &format!("kb-domain-{}", domain.unwrap_or("all")),
                        label,
                        move || store.read(|app| app.kb_domain_filter.as_deref() == domain),
                        move || store.set_kb_domain_filter(domain.map(str::to_owned)),
                    )
                })),
        )
}

fn hit_card(store: AppStore, row: ReadSignal<(usize, KbHitView)>) -> impl IntoElement {
    let idx = row.with_untracked(|(idx, _)| *idx);
    clickable_row(
        &format!("kb-hit-{idx}"),
        move || {
            store.read(|app| matches!(&app.inspector, Some(InspectorState::KbHit(selected)) if row.with(|(_, h)| h == selected)))
        },
        move || store.mutate(|app| app.open_kb_hit_inspector(row.get_untracked().1)),
        view()
            .p_4()
            .gap_2()
            .rounded(ui::radius)
            .border_1()
            .border_color(ui::border_color)
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        text(move || row.with(|(_, h)| SharedString::from(h.title.clone())))
                            .flex_1()
                            .min_w_0()
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::fg),
                    )
                    .child(pill_badge(
                        move || row.with(|(_, h)| SharedString::from(source_label(h))),
                        false,
                    )),
            )
            .child(
                text(move || row.with(|(_, h)| SharedString::from(h.snippet.clone())))
                    .text_sm()
                    .line_height(px(22.0))
                    .number_of_lines(3)
                    .text_color(ui::fg),
            )
            .child(
                text(move || {
                    row.with(|(_, h)| {
                        let date = format_kb_updated_at(&h.updated_at);
                        SharedString::from(
                            [h.heading.trim(), &date]
                                .into_iter()
                                .filter(|v| !v.is_empty())
                                .collect::<Vec<_>>()
                                .join(" · "),
                        )
                    })
                })
                .text_xs()
                .number_of_lines(1)
                .tabular_nums()
                .text_color(ui::muted_fg),
            ),
    )
}

#[derive(Clone, Copy, PartialEq)]
enum SearchState {
    Initial,
    Loading,
    Offline,
    NotSearched,
    Error,
    Empty,
    Results,
}

fn results(store: AppStore, draft: Signal<String>) -> impl IntoElement {
    let state = computed(move || {
        store.read(|app| {
            if app.kb_explorer_query.chars().count() < KB_SEARCH_MIN_CHARS {
                SearchState::Initial
            } else if !app.session.connection.state().is_connected() {
                SearchState::Offline
            } else if app.kb_explorer_loading {
                SearchState::Loading
            } else if app.kb_explorer_error.is_some() {
                SearchState::Error
            } else if let Some(reply) = app.kb_explorer_reply.as_ref() {
                if reply.hits.is_empty() {
                    SearchState::Empty
                } else {
                    SearchState::Results
                }
            } else {
                SearchState::NotSearched
            }
        })
    });
    view()
        .test_id("knowledge-results")
        .gap_3()
        .pt_4()
        .border_t_1()
        .border_color(ui::border_color)
        .child(when(
            move || state.get() == SearchState::Initial,
            move || {
                view()
                    .test_id("kb-initial-empty")
                    .gap_3()
                    .child(section_heading("想找哪条记录？"))
                    .child(
                        text("输入至少 2 个字，或选一个关键词查看相关原文。")
                            .text_sm()
                            .text_color(ui::muted_fg),
                    )
                    .child(
                        view().flex_row().flex_wrap().gap_2().children(
                            ["本周进展", "发布说明", "风险待办"]
                                .into_iter()
                                .enumerate()
                                .map(move |(idx, label)| {
                                    action_button(
                                        &format!("kb-quick-query-{idx}"),
                                        label,
                                        false,
                                        || false,
                                        move || {
                                            draft.set(label.to_owned());
                                            store.set_knowledge_query(label.to_owned());
                                        },
                                    )
                                }),
                        ),
                    )
            },
        ))
        .child(when(
            move || state.get() == SearchState::Loading,
            || {
                text("正在检索知识库…")
                    .test_id("kb-loading")
                    .text_sm()
                    .text_color(ui::muted_fg)
            },
        ))
        .child(when(
            move || {
                matches!(
                    state.get(),
                    SearchState::Error | SearchState::Offline | SearchState::NotSearched
                )
            },
            move || {
                view()
                    .test_id("kb-error")
                    .p_3()
                    .gap_2()
                    .items_start()
                    .rounded(ui::radius)
                    .bg(ui::status_pending_soft)
                    .child(
                        text(move || {
                            SharedString::from(match state.get() {
                                SearchState::Offline => "连接已断开，请在恢复连接后重试。",
                                SearchState::NotSearched => {
                                    "当前搜索条件尚未执行检索，点击下方按钮立即检索。"
                                }
                                _ => "检索失败，请检查主端连接后重试。",
                            })
                        })
                        .text_sm()
                        .text_color(ui::fg),
                    )
                    .child(action_button(
                        "kb-retry",
                        "重新检索",
                        false,
                        move || store.read(|app| !app.session.connection.state().is_connected()),
                        move || store.set_knowledge_query(draft.get_untracked()),
                    ))
            },
        ))
        .child(when(
            move || state.get() == SearchState::Empty,
            move || {
                view()
                    .test_id("kb-no-results")
                    .items_start()
                    .gap_2()
                    .child(section_heading("未找到匹配内容"))
                    .child(
                        text("试试更短的关键词，或扩大搜索范围。")
                            .text_sm()
                            .text_color(ui::muted_fg),
                    )
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(action_button(
                                "kb-clear-filters",
                                move || {
                                    SharedString::from(
                                        if store.read(|app| app.kb_domain_filter.is_some()) {
                                            "清除筛选"
                                        } else {
                                            "清空搜索"
                                        },
                                    )
                                },
                                false,
                                || false,
                                move || {
                                    if store.read_untracked(|app| app.kb_domain_filter.is_some()) {
                                        store.set_kb_domain_filter(None);
                                    } else {
                                        draft.set(String::new());
                                        store.set_knowledge_query(String::new());
                                    }
                                },
                            ))
                            .child(action_button(
                                "kb-empty-retry",
                                "重新检索",
                                false,
                                || false,
                                move || store.set_knowledge_query(draft.get_untracked()),
                            )),
                    )
            },
        ))
        .child(when(
            move || state.get() == SearchState::Results,
            move || {
                let hits = computed(move || {
                    store.read(|app| {
                        app.kb_explorer_reply
                            .as_ref()
                            .map(|r| r.hits.iter().cloned().enumerate().collect::<Vec<_>>())
                            .unwrap_or_default()
                    })
                });
                view()
                    .gap_3()
                    .child(
                        text(move || {
                            SharedString::from(format!(
                                "{} 条结果 · 点开查看原文摘录",
                                hits.with(Vec::len)
                            ))
                        })
                        .text_xs()
                        .text_color(ui::muted_fg),
                    )
                    .child(each(
                        hits,
                        |(idx, _)| *idx,
                        move |row, _| hit_card(store, row),
                    ))
            },
        ))
}

pub(crate) fn knowledge_view(store: AppStore) -> impl IntoElement {
    let draft = signal(store.read_untracked(|app| app.kb_explorer_query.clone()));
    // Re-dispatch automatically when the hub reconnects after a query/filter changed offline.
    // Subscribe to a narrow `computed` bool so unrelated store ticks never re-run this effect.
    let connected =
        computed(move || store.read(|app| app.session.connection.state().is_connected()));
    effect(move || {
        if connected.get()
            && store.read_untracked(|app| {
                app.kb_explorer_query.chars().count() >= KB_SEARCH_MIN_CHARS
                    && app.kb_explorer_reply.is_none()
                    && !app.kb_explorer_loading
                    && app.kb_explorer_error.is_none()
            })
        {
            store.set_knowledge_query(draft.get_untracked());
        }
    });
    scroll()
        .test_id("knowledge-view")
        .flex_1()
        .min_w_0()
        .bg(ui::surface_bg)
        .child(
            view().w_full().items_center().px_6().pt_8().pb_10().child(
                view()
                    .w_full()
                    .max_w(px(840.0))
                    .gap_5()
                    .child(overview(store))
                    .child(search_controls(store, draft))
                    .child(results(store, draft)),
            ),
        )
}
