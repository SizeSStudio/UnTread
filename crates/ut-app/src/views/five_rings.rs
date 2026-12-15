//! Five-ring overview. Keep the strip in place while the reader narrows the detail list.

use nsh_core::prelude::*;
use ut_client::app_state::{
    ProjectMode, SettingsSection, format_clock, format_day_label, local_day,
};
use ut_protocol::api::views::{FiveRingSlotView, RingHighlightView};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{action_button, clickable_row, empty_state, quiet_button, status_dot},
};

fn subtitle(id: &str) -> &'static str {
    match id {
        "do" => "事项与项目",
        "read" => "知识与来源",
        "cross" => "多方互参",
        "aware" => "复盘与前瞻",
        "change" => "记忆与规则",
        _ => "近况",
    }
}

// The summary carries counts, not a health grade. Only pending decisions need attention.
fn dot(row: ReadSignal<FiveRingSlotView>) -> impl IntoElement {
    status_dot(move || {
        row.with(|ring| match (ring.id.as_str(), ring.metric_value) {
            ("do", 1..) => ui::status_pending_color(),
            (_, 0) => ui::muted_fg(),
            ("read" | "cross" | "aware" | "change", _) => ui::status_online_color(),
            _ => ui::muted_fg(),
        })
    })
}

fn open_highlight(store: AppStore, ring: &str, target: &str) {
    match target.split_once(':') {
        Some(("project", pid)) => store.open_project(pid.into(), ProjectMode::Dossier),
        Some(("thread", lane)) => store.select_thread(lane.into()),
        Some(("self", path)) => store.open_chart_self_page(path.to_owned()),
        _ => match target {
            "board" => store.open_board(),
            "knowledge" => store.open_knowledge(),
            "chart" => store.open_chart(),
            "settings" => store.open_settings(SettingsSection::General),
            "today" => store.open_today(),
            _ if ring == "read" => store.open_knowledge(),
            _ if ring == "do" => store.open_board(),
            _ if ring == "aware" => store.open_chart(),
            _ => store.open_today(),
        },
    }
}

fn ring_tab(row: ReadSignal<FiveRingSlotView>, focus: Signal<Option<String>>) -> impl IntoElement {
    let id = row.with(|r| r.id.clone());
    let active = computed(move || row.with(|r| focus.with(|f| f.as_ref() == Some(&r.id))));
    view()
        .flex_1()
        .min_w(px(115.0))
        .rounded(ui::radius)
        .border_1()
        .border_color(move || {
            if active.get() {
                ui::fg()
            } else {
                ui::border_color()
            }
        })
        .bg(ui::card_bg)
        .child(clickable_row(
            &format!("ring-tab-{id}"),
            move || active.get(),
            move || focus.set((!active.get()).then(|| row.with(|r| r.id.clone()))),
            view()
                .p_3()
                .gap_2()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text(move || row.with(|r| SharedString::from(r.name.clone())))
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                        )
                        .child(dot(row)),
                )
                .child(text(subtitle(&id)).text_xs().text_color(ui::muted_fg))
                .child(
                    text(move || row.with(|r| SharedString::from(r.summary.clone())))
                        .text_sm()
                        .line_height(px(20.0))
                        .number_of_lines(3)
                        .text_color(ui::fg),
                ),
        ))
}

fn ring_card(store: AppStore, row: ReadSignal<FiveRingSlotView>) -> impl IntoElement {
    let id = row.with(|r| r.id.clone());
    let highlights = computed(move || {
        row.with(|r| r.highlights.iter().cloned().enumerate().collect::<Vec<_>>())
    });
    view()
        .test_id(&format!("ring-card-{id}"))
        .p_4()
        .gap_2()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_3()
                .child(dot(row))
                .child(
                    text(move || row.with(|r| SharedString::from(r.name.clone())))
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg),
                )
                .child(
                    text(subtitle(&id))
                        .flex_1()
                        .text_sm()
                        .text_color(ui::muted_fg),
                )
                .child(
                    text(move || row.with(|r| SharedString::from(r.metric_label.clone())))
                        .text_xs()
                        .text_color(ui::muted_fg),
                )
                .child(
                    text(move || row.with(|r| SharedString::from(r.metric_value.to_string())))
                        .tabular_nums()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg),
                ),
        )
        .child(
            text(move || row.with(|r| SharedString::from(r.summary.clone())))
                .text_sm()
                .text_color(ui::fg),
        )
        .child(each(
            highlights,
            |(index, _): &(usize, RingHighlightView)| *index,
            move |item, _| {
                let index = item.with(|(i, _)| *i);
                clickable_row(
                    &format!("ring-highlight-{id}-{index}"),
                    || false,
                    move || {
                        let target = item.with(|(_, h)| h.target.clone().unwrap_or_default());
                        let ring = row.with(|r| r.id.clone());
                        open_highlight(store, &ring, &target);
                    },
                    view()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .px_2()
                        .py_2()
                        .border_t_1()
                        .border_color(ui::border_color)
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap_1()
                                .child(
                                    text(move || {
                                        item.with(|(_, h)| SharedString::from(h.title.clone()))
                                    })
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ui::fg),
                                )
                                .child(when(
                                    move || item.with(|(_, h)| h.detail.is_some()),
                                    move || {
                                        text(move || {
                                            item.with(|(_, h)| {
                                                SharedString::from(match h.detail.as_deref() {
                                                    Some(s) if s.starts_with("self/") => {
                                                        "打开个人档案".to_owned()
                                                    }
                                                    Some(s) => s
                                                        .replace("self/reviews/", "个人复盘")
                                                        .replace("self/", "个人档案"),
                                                    None => String::new(),
                                                })
                                            })
                                        })
                                        .text_xs()
                                        .text_color(ui::muted_fg)
                                    },
                                )),
                        )
                        .child(text("›").text_lg().text_color(ui::muted_fg)),
                )
            },
        ))
}

pub(crate) fn five_rings_view(store: AppStore) -> AnyElement {
    let focus = signal(None::<String>);
    // A route can open before its first reply, with the previous hub's snapshot still present.
    let snapshot = computed(move || {
        store.read(|app| {
            if app.session.connection.state().is_connected()
                && !app.five_rings_loading
                && app.five_rings_error.is_none()
            {
                app.five_rings.clone()
            } else {
                None
            }
        })
    });
    let rings = computed(move || {
        snapshot.with(|summary| {
            summary
                .as_ref()
                .map(|v| v.rings.clone())
                .unwrap_or_default()
        })
    });
    let visible = computed(move || {
        rings.with(|all| {
            let selected = focus.get();
            let matched: Vec<_> = all
                .iter()
                .filter(|r| selected.as_ref().is_none_or(|id| id == &r.id))
                .cloned()
                .collect();
            if matched.is_empty() && !all.is_empty() {
                all.clone()
            } else {
                matched
            }
        })
    });
    let loading = computed(move || store.read(|app| app.five_rings_loading));
    let connected =
        computed(move || store.read(|app| app.session.connection.state().is_connected()));
    let failed = computed(move || store.read(|app| app.five_rings_error.is_some()));
    // Auto-refresh once a live connection settles if the user opened Five Rings while offline.
    effect(move || {
        if connected.get()
            && store.read_untracked(|app| {
                app.five_rings.is_none()
                    && !app.five_rings_loading
                    && app.five_rings_error.is_none()
            })
        {
            store.refresh_five_rings();
        }
    });
    view()
        .test_id("five-rings-view")
        .flex_1()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap_3()
                .px_6()
                .py_4()
                .border_b_1()
                .border_color(ui::border_color)
                .child(
                    view()
                        .flex_1()
                        .gap_1()
                        .child(
                            text("五环视图")
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                        )
                        .child(
                            text("办 · 读 · 参 · 觉 · 改 五环实时态势")
                                .text_sm()
                                .text_color(ui::muted_fg),
                        ),
                )
                .child(
                    text(move || {
                        let generated_at =
                            snapshot.with(|summary| summary.as_ref().map(|v| v.generated_at));
                        let Some(ts) = generated_at else {
                            return SharedString::default();
                        };
                        store.read(|app| {
                            let offset = app.timeline_utc_offset_minutes;
                            SharedString::from(format!(
                                "{} {} 更新",
                                format_day_label(local_day(ts, offset), app.timeline_today()),
                                format_clock(ts, offset)
                            ))
                        })
                    })
                    .text_xs()
                    .tabular_nums()
                    .text_color(ui::muted_fg),
                )
                .child(action_button(
                    "five-rings-refresh-btn",
                    "刷新",
                    false,
                    move || loading.get() || !connected.get(),
                    move || store.refresh_five_rings(),
                )),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .w_full()
                    .max_w(px(1080.0))
                    .self_center()
                    .gap_3()
                    .p_6()
                    .child(when(
                        move || !connected.get(),
                        || empty_state("当前离线，连接后可刷新五环。"),
                    ))
                    .child(when(
                        move || connected.get() && loading.get(),
                        || empty_state("正在更新五环…"),
                    ))
                    .child(when(
                        move || connected.get() && failed.get(),
                        || {
                            text("五环更新失败，请重试。")
                                .test_id("five-rings-error")
                                .text_sm()
                                .text_color(ui::status_danger_color)
                        },
                    ))
                    .child(when(
                        move || {
                            connected.get()
                                && !loading.get()
                                && !failed.get()
                                && rings.with(Vec::is_empty)
                        },
                        || empty_state("暂时没有五环数据。"),
                    ))
                    .child(view().flex_row().flex_wrap().gap_2().child(each(
                        rings,
                        |r: &FiveRingSlotView| r.id.clone(),
                        move |row, _| ring_tab(row, focus),
                    )))
                    .child(when(
                        move || !rings.with(Vec::is_empty),
                        move || {
                            view().flex_row().child(quiet_button(
                                "ring-all",
                                "全部五环",
                                move || focus.with(Option::is_none),
                                || false,
                                move || focus.set(None),
                            ))
                        },
                    ))
                    .child(each(
                        visible,
                        |r: &FiveRingSlotView| r.id.clone(),
                        move |row, _| ring_card(store, row),
                    )),
            ),
        )
        .into_element()
}
