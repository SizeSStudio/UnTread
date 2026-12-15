//! S3 cross-project 5-column Kanban board (12 §9.1).
//!
//! A pure view over `DesktopAppState::board_columns`: every card re-reads its item signal, so a
//! thread moving from `进行中` to `近期完成` or a renamed project updates in place.

use nsh_core::prelude::*;
use ut_client::app_state::{BoardCard, BoardColumn, BoardColumnKind, format_clock, local_day};
use ut_protocol::api::types::ProjectId;

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{MenuOption, ime_input_field, menu_select, pill_badge, quiet_button, status_dot},
    icons::{Icon, icon},
};

/// Column width: wide enough for two-line titles without crushing CJK text.
const COLUMN_WIDTH: f32 = 272.0;
/// `menu_select` value of the `全部项目` row.
const ALL_PROJECTS: &str = "__all__";

pub(crate) fn board_view(store: AppStore) -> AnyElement {
    let selected_project = signal(None::<ProjectId>);
    let search_query = signal(String::new());
    let columns = computed(move || {
        store.read(|app| app.board_columns(selected_project.get().as_ref(), &search_query.get()))
    });

    view()
        .test_id("board-view")
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .bg(ui::surface_bg)
        .child(header(store, columns, selected_project, search_query))
        .child(
            scroll().horizontal().flex_1().child(
                view()
                    .test_id("board-columns")
                    .h_full()
                    .flex_row()
                    .items_stretch()
                    .gap_4()
                    .px_8()
                    .pb_6()
                    .children(
                        BoardColumnKind::ALL
                            .into_iter()
                            .map(move |kind| board_column(store, columns, kind)),
                    ),
            ),
        )
        .into_element()
}

fn header(
    store: AppStore,
    columns: Memo<Vec<BoardColumn>>,
    selected_project: Signal<Option<ProjectId>>,
    search_query: Signal<String>,
) -> impl IntoElement {
    let count = move |kind: BoardColumnKind| {
        columns.with(|cols| {
            cols.iter()
                .find(|c| c.kind == kind)
                .map_or(0, |c| c.cards.len())
        })
    };
    let summary = computed(move || {
        let total: usize = columns.with(|cols| cols.iter().map(|c| c.cards.len()).sum());
        let running = count(BoardColumnKind::Running);
        let decide = count(BoardColumnKind::Decide);
        if total == 0 {
            "眼下没有需要跟进的条目".to_owned()
        } else {
            format!("共 {total} 条 · 进行中 {running} · 待定夺 {decide}")
        }
    });
    let projects = computed(move || {
        store.read(|app| {
            app.session
                .store
                .projects_sorted()
                .into_iter()
                .filter(|p| !p.archived)
                .map(|p| (p.id.clone(), p.name.clone()))
                .collect::<Vec<_>>()
        })
    });
    // Reset stale filter if the selected project is archived or removed while on the board.
    effect(move || {
        let stale = selected_project.with_untracked(|sel| {
            sel.as_ref()
                .is_some_and(|id| projects.with(|ps| !ps.iter().any(|(pid, _)| pid == id)))
        });
        if stale {
            selected_project.set(None);
        }
    });
    let filter_label = computed(move || {
        selected_project.with(|sel| {
            sel.as_ref()
                .and_then(|id| {
                    projects.with(|ps| ps.iter().find(|(pid, _)| pid == id).map(|(_, n)| n.clone()))
                })
                .unwrap_or_else(|| "全部项目".to_owned())
        })
    });
    let filtering = computed(move || {
        selected_project.with(Option::is_some) || search_query.with(|q| !q.trim().is_empty())
    });

    view()
        .px_8()
        .pt_6()
        .pb_4()
        .gap_4()
        .child(
            view()
                .flex_row()
                .items_end()
                .justify_between()
                .gap_4()
                .child(
                    view()
                        .gap_1()
                        .child(
                            view().test_id("board-title").child(
                                text("跨项目看板")
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::fg),
                            ),
                        )
                        .child(
                            view().test_id("board-summary").child(
                                text(move || SharedString::from(summary.get()))
                                    .text_sm()
                                    .tabular_nums()
                                    .text_color(ui::muted_fg),
                            ),
                        ),
                ),
        )
        .child(
            view()
                .test_id("board-toolbar")
                .flex_row()
                .items_center()
                .gap_2()
                .child(menu_select(
                    "board-project-filter",
                    "按项目筛选",
                    move || SharedString::from(filter_label.get()),
                    176.0,
                    move || {
                        let mut items = vec![MenuOption::new(ALL_PROJECTS, "全部项目")];
                        items.extend(projects.with(|ps| {
                            ps.iter()
                                .map(|(id, name)| MenuOption::new(id.0.clone(), name.clone()))
                                .collect::<Vec<_>>()
                        }));
                        items
                    },
                    move || {
                        Some(
                            selected_project
                                .with(|s| s.as_ref().map(|p| p.0.clone()))
                                .unwrap_or_else(|| ALL_PROJECTS.to_owned()),
                        )
                    },
                    || false,
                    move |value| {
                        if value == ALL_PROJECTS {
                            selected_project.set(None);
                        } else {
                            selected_project.set(Some(ProjectId::from(value)));
                        }
                    },
                ))
                .child(
                    view()
                        .w(px(300.0))
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(icon(Icon::Search, 13.0, ui::muted_fg))
                        .child(ime_input_field(
                            "board-search-input",
                            "筛选项目、标题或摘要…",
                            || false,
                            move || search_query.get(),
                            move |v| search_query.set(v.to_owned()),
                            |_| {},
                        )),
                )
                .child(when(
                    move || filtering.get(),
                    move || {
                        quiet_button(
                            "board-clear-filters",
                            "清空筛选",
                            || false,
                            || false,
                            move || {
                                selected_project.set(None);
                                search_query.set(String::new());
                            },
                        )
                    },
                )),
        )
}

fn column_test_id(kind: BoardColumnKind) -> &'static str {
    match kind {
        BoardColumnKind::Decide => "board-col-decide",
        BoardColumnKind::Running => "board-col-running",
        BoardColumnKind::Waiting => "board-col-waiting",
        BoardColumnKind::Review => "board-col-review",
        BoardColumnKind::Done => "board-col-done",
    }
}

fn column_dot(kind: BoardColumnKind) -> AdaptiveColor {
    match kind {
        BoardColumnKind::Decide => ui::status_pending_color(),
        BoardColumnKind::Running => ui::status_online_color(),
        BoardColumnKind::Waiting => ui::muted_fg(),
        BoardColumnKind::Review => ui::status_unread_color(),
        // Settled work: the sage of progress, quieter than live runs.
        BoardColumnKind::Done => ui::status_online_color().opacity(0.5),
    }
}

fn board_column(
    store: AppStore,
    columns: Memo<Vec<BoardColumn>>,
    kind: BoardColumnKind,
) -> impl IntoElement {
    let cards = computed(move || {
        columns.with(|cols| {
            cols.iter()
                .find(|c| c.kind == kind)
                .map(|c| c.cards.clone())
                .unwrap_or_default()
        })
    });
    let test_id = column_test_id(kind);
    view()
        .test_id(test_id)
        .w(px(COLUMN_WIDTH))
        .min_w(px(COLUMN_WIDTH))
        .flex_shrink_0()
        .min_h(px(0.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::sidebar_bg)
        .child(
            view()
                .px_3()
                .pt_3()
                .pb_2()
                .gap_0p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(status_dot(move || column_dot(kind)))
                        .child(
                            text(kind.label())
                                .flex_1()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                        )
                        .child(
                            view()
                                .test_id(&format!("{test_id}-count"))
                                .child(pill_badge(
                                    move || SharedString::from(cards.with(Vec::len).to_string()),
                                    false,
                                )),
                        ),
                )
                .child(
                    text(kind.subtitle())
                        .text_xs()
                        .number_of_lines(1)
                        .text_color(ui::muted_fg),
                ),
        )
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                view()
                    .px_2()
                    .pb_2()
                    .gap_2()
                    .child(when(
                        move || cards.with(Vec::is_empty),
                        move || {
                            view()
                                .test_id(&format!("{test_id}-empty"))
                                .py_6()
                                .items_center()
                                .child(text("暂无条目").text_xs().text_color(ui::muted_fg))
                        },
                    ))
                    .child(each(
                        cards,
                        |c: &BoardCard| c.id.clone(),
                        move |card, _| board_card(store, card),
                    )),
            ),
        )
}

/// `board-card-thread-lane-1` from `thread:lane-1`.
pub(crate) fn card_test_id(raw: &str) -> String {
    let id: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("board-card-{id}")
}

/// `HH:MM` today, `MM-DD HH:MM` otherwise; empty when the card has no time.
fn card_time(ts: i64, offset_minutes: i32, today: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let clock = format_clock(ts, offset_minutes);
    if local_day(ts, offset_minutes) == today {
        clock
    } else {
        let (_, m, d) = ut_client::app_state::civil_from_days(local_day(ts, offset_minutes));
        format!("{m:02}-{d:02} {clock}")
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn board_card(store: AppStore, card: ReadSignal<BoardCard>) -> impl IntoElement {
    // The key is the card id, so the test id stays fixed for this row.
    let test_id = card_test_id(&card.get_untracked().id);
    let offset = computed(move || store.read(|app| app.timeline_utc_offset_minutes));
    let time = computed(move || {
        let offset = offset.get();
        let today = local_day(now_ms(), offset);
        card.with(|c| card_time(c.updated_at, offset, today))
    });
    let has_project = computed(move || card.with(|c| c.project_name.is_some()));
    ui::controls::clickable_row(
        &test_id,
        || false,
        move || store.open_board_target(card.get_untracked().target),
        view()
            .w_full()
            .p_3()
            .gap_1p5()
            .rounded(px(10.0))
            .border_1()
            .border_color(ui::border_color)
            .bg(ui::surface_bg)
            .hover(|s| s.bg(ui::accent_bg))
            .child(
                text(move || card.with(|c| SharedString::from(c.title.clone())))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .number_of_lines(2)
                    .text_color(ui::fg),
            )
            .child(when(
                move || card.with(|c| !c.subtitle.trim().is_empty()),
                move || {
                    text(move || card.with(|c| SharedString::from(c.subtitle.clone())))
                        .text_xs()
                        .number_of_lines(2)
                        .text_color(ui::muted_fg)
                },
            ))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .pt_0p5()
                    .child(when(
                        move || has_project.get(),
                        move || {
                            view().min_w(px(0.0)).flex_shrink(1.0).child(pill_badge(
                                move || {
                                    card.with(|c| {
                                        SharedString::from(
                                            c.project_name.clone().unwrap_or_default(),
                                        )
                                    })
                                },
                                false,
                            ))
                        },
                    ))
                    .child(
                        view()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .border_1()
                            .border_color(ui::border_color)
                            .child(
                                text(move || card.with(|c| SharedString::from(c.badge.clone())))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .number_of_lines(1)
                                    .text_color(ui::muted_fg),
                            ),
                    )
                    .child(view().flex_1())
                    .child(
                        text(move || SharedString::from(time.get()))
                            .text_xs()
                            .tabular_nums()
                            .text_color(ui::muted_fg),
                    ),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_ids_are_selector_safe() {
        assert_eq!(card_test_id("thread:lane-1"), "board-card-thread-lane-1");
        assert_eq!(card_test_id("outbox:ob/2"), "board-card-outbox-ob-2");
    }

    #[test]
    fn card_times_show_clock_today_and_date_otherwise() {
        // 2026-12-15 08:30 UTC = 16:30 at UTC+8.
        let ts = 1_797_323_400_000;
        let today = local_day(ts, 480);
        assert_eq!(card_time(ts, 480, today), "16:30");
        assert_eq!(card_time(ts, 480, today + 1), "12-15 16:30");
        assert_eq!(card_time(0, 480, today), "");
    }
}
