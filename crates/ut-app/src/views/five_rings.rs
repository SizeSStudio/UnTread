//! Five-ring overview. Keep the strip in place while the reader narrows the detail list; a focused
//! ring opens its owner-only workbench (Wave 3: 办事体检, 随手记 / 身体 / 时间线, 六爻与互参账本,
//! 前瞻与复盘, 习气与节律) under its card. Privacy is enforced by the hub, so the page stays quiet.

use std::rc::Rc;

use nsh_core::prelude::*;
use ut_client::app_state::{
    ProjectMode, SettingsSection, format_clock, format_day_label, local_day,
};
use ut_protocol::api::types::TsMs;
use ut_protocol::api::views::{
    BodyEntryKindView, BodyEntryView, CrosscheckSourcesView, CrosscheckView, FiveRingSlotView,
    LifeNoteView, LifeWorkbenchView, LiuyaoLineView, OutlookHorizonView, OutlookItemView,
    OutlookView, PersonalReviewKindView, PersonalReviewStatusView, PersonalReviewView,
    PersonalTimelineItemView, ReadingView, RevisitEntryView, RevisitFeelingView, RingHighlightView,
    SelfItemKindView, SelfItemPolarityView, SelfItemStatusView, SelfItemView,
    WeeklyWorkCheckupView,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        action_button, clickable_row, empty_state, ime_input_field, pill_badge, quiet_button,
        section_label, segmented_control, status_dot, text_field,
    },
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

// ---------------------------------------------------------------- Wave 3 life workbench

/// How many entries each ledger loads; the write receipts reload with the same window.
const LIFE_LIMIT: u32 = 30;

/// One slice of the owner's life workbench, empty until the first reply lands.
fn life_slice<T>(
    store: AppStore,
    pick: fn(&LifeWorkbenchView) -> &Vec<T>,
) -> impl Fn() -> Vec<T> + Copy
where
    T: Clone + 'static,
{
    move || {
        store.read(|app| {
            app.life_workbench
                .as_ref()
                .map(pick)
                .cloned()
                .unwrap_or_default()
        })
    }
}

fn life_text(
    store: AppStore,
    pick: fn(&LifeWorkbenchView) -> String,
) -> impl Fn() -> SharedString + Copy {
    move || {
        store.read(|app| {
            SharedString::from(app.life_workbench.as_ref().map(pick).unwrap_or_default())
        })
    }
}

fn stamp(store: AppStore, ts: TsMs) -> SharedString {
    store.read(|app| {
        let offset = app.timeline_utc_offset_minutes;
        SharedString::from(format!(
            "{} {}",
            format_day_label(local_day(ts, offset), app.timeline_today()),
            format_clock(ts, offset)
        ))
    })
}

fn feeling_label(f: RevisitFeelingView) -> &'static str {
    match f {
        RevisitFeelingView::Resonant => "应验",
        RevisitFeelingView::Neutral => "一般",
        RevisitFeelingView::NotYet => "未显",
    }
}

fn feeling_from(id: &str) -> RevisitFeelingView {
    match id {
        "neutral" => RevisitFeelingView::Neutral,
        "not_yet" => RevisitFeelingView::NotYet,
        _ => RevisitFeelingView::Resonant,
    }
}

fn review_status_label(s: PersonalReviewStatusView) -> &'static str {
    match s {
        PersonalReviewStatusView::Done => "已落档",
        PersonalReviewStatusView::InDialogue => "对话中",
        PersonalReviewStatusView::Drafted => "草稿",
        PersonalReviewStatusView::NotDiscussed => "未聊",
    }
}

fn review_kind_label(k: PersonalReviewKindView) -> &'static str {
    match k {
        PersonalReviewKindView::Matter => "事项",
        PersonalReviewKindView::Daily => "日",
        PersonalReviewKindView::Weekly => "周",
        PersonalReviewKindView::Monthly => "月",
    }
}

fn horizon_label(h: OutlookHorizonView) -> &'static str {
    match h {
        OutlookHorizonView::Day => "日",
        OutlookHorizonView::Week => "周",
        OutlookHorizonView::Month => "月",
    }
}

fn polarity_label(p: SelfItemPolarityView) -> &'static str {
    match p {
        SelfItemPolarityView::Drain => "耗",
        SelfItemPolarityView::Nourish => "养",
        SelfItemPolarityView::Neutral => "中性",
    }
}

fn self_status_label(s: SelfItemStatusView) -> &'static str {
    match s {
        SelfItemStatusView::Candidate => "候选",
        SelfItemStatusView::Confirmed => "已认可",
        SelfItemStatusView::SeeOff => "送一程",
        SelfItemStatusView::Conflicted => "对不上",
        SelfItemStatusView::Faded => "淡了",
        SelfItemStatusView::Dropped => "已放下",
    }
}

fn kind_label(k: SelfItemKindView) -> &'static str {
    match k {
        SelfItemKindView::Habit => "习气",
        SelfItemKindView::Rhythm => "节律",
    }
}

/// `3 8 5` / `3,8,5` → three positive numbers (数字起卦).
fn parse_numbers(raw: &str) -> Option<Vec<u32>> {
    let v = raw
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u32>().ok())
        .collect::<Option<Vec<_>>>()?;
    (v.len() == 3 && v.iter().all(|&n| n > 0)).then_some(v)
}

/// `789776` / `7 8 9 7 7 6` → six line values (6/7/8/9), bottom line first (铜钱起卦).
fn parse_coins(raw: &str) -> Option<Vec<u8>> {
    let v: Vec<u8> = raw
        .chars()
        .filter(char::is_ascii_digit)
        .map(|c| c as u8 - b'0')
        .collect();
    (v.len() == 6 && v.iter().all(|d| (6..=9).contains(d))).then_some(v)
}

/// `7.5` hours → minutes; blank or nonsense records no sleep.
fn parse_sleep_minutes(raw: &str) -> Option<u32> {
    let hours: f32 = raw.trim().parse().ok()?;
    (hours > 0.0 && hours <= 24.0).then(|| (hours * 60.0).round() as u32)
}

fn line_name(index: u8) -> &'static str {
    match index {
        1 => "初爻",
        2 => "二爻",
        3 => "三爻",
        4 => "四爻",
        5 => "五爻",
        _ => "上爻",
    }
}

/// Hairline card shared by every life block.
fn life_block(
    test_id: &str,
    title: &'static str,
    hint: &'static str,
    body: impl IntoElement,
) -> impl IntoElement {
    view()
        .test_id(test_id)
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
                .gap_2()
                .child(
                    text(title)
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg),
                )
                .child(text(hint).flex_1().text_xs().text_color(ui::muted_fg)),
        )
        .child(body)
}

fn muted_line(content: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(content)
        .text_xs()
        .line_height(px(18.0))
        .text_color(ui::muted_fg)
}

fn body_line(content: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(content)
        .text_sm()
        .line_height(px(20.0))
        .text_color(ui::fg)
}

/// Labelled block of frozen text; hidden when the field is blank.
fn frozen_field(
    label: &'static str,
    value: impl Fn() -> String + Copy + 'static,
) -> impl IntoElement {
    when(
        move || !value().trim().is_empty(),
        move || {
            view()
                .flex_row()
                .gap_2()
                .child(
                    text(label)
                        .w(px(44.0))
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::muted_fg),
                )
                .child(
                    text(move || SharedString::from(value()))
                        .flex_1()
                        .min_w(px(0.0))
                        .text_sm()
                        .line_height(px(20.0))
                        .text_color(ui::fg),
                )
        },
    )
}

/// Append-only revisit history: every entry stays, newest last.
fn revisit_history(
    store: AppStore,
    test_id: String,
    items: impl Fn() -> Vec<RevisitEntryView> + Copy + 'static,
) -> impl IntoElement {
    when(
        move || !items().is_empty(),
        move || {
            view()
                .test_id(&test_id)
                .gap_1()
                .pl_3()
                .border_l_1()
                .border_color(ui::border_color)
                .child(each(
                    items,
                    |r: &RevisitEntryView| r.id.clone(),
                    move |rv, _| {
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                text(move || {
                                    rv.with(|r| SharedString::from(feeling_label(r.feeling)))
                                })
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::fg),
                            )
                            .child(
                                text(move || {
                                    rv.with(|r| SharedString::from(r.owner_words.clone()))
                                })
                                .flex_1()
                                .min_w(px(0.0))
                                .text_xs()
                                .text_color(ui::fg),
                            )
                            .child(muted_line(move || {
                                rv.with(|r| stamp(store, r.revisited_at))
                            }))
                    },
                ))
        },
    )
}

/// `追加回看`: a feeling plus the owner's own words. The frozen text above never changes.
fn revisit_form(
    prefix: String,
    on_submit: impl Fn(RevisitFeelingView, String) -> bool + 'static,
) -> impl IntoElement {
    let open = signal(false);
    let feeling = signal("resonant");
    let words = signal(String::new());
    let on_submit = Rc::new(on_submit);
    let submit: Rc<dyn Fn()> = Rc::new(move || {
        let w = words.get_untracked().trim().to_owned();
        if w.is_empty() {
            return;
        }
        if on_submit(feeling_from(feeling.get_untracked()), w) {
            words.set(String::new());
            feeling.set("resonant");
            open.set(false);
        }
    });
    let toggle_id = format!("{prefix}-revisit-toggle");
    view()
        .gap_2()
        .child(view().flex_row().child(quiet_button(
            &toggle_id,
            move || SharedString::from(if open.get() { "收起" } else { "追加回看" }),
            move || open.get(),
            || false,
            move || open.update(|o| *o = !*o),
        )))
        .child(when(
            move || open.get(),
            move || {
                let on_enter = submit.clone();
                let on_press = submit.clone();
                view()
                    .test_id(&format!("{prefix}-revisit-form"))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(segmented_control(
                        &format!("{prefix}-revisit-feeling"),
                        vec![
                            ("resonant", "应验"),
                            ("neutral", "一般"),
                            ("not_yet", "未显"),
                        ],
                        move || feeling.get(),
                        move |v| feeling.set(v),
                    ))
                    .child(ime_input_field(
                        &format!("{prefix}-revisit-input"),
                        "用你自己的话写一句对照…",
                        || false,
                        move || words.get(),
                        move |v| words.set(v.to_owned()),
                        move |_| on_enter(),
                    ))
                    .child(action_button(
                        &format!("{prefix}-revisit-submit"),
                        "追加",
                        true,
                        move || words.with(|w| w.trim().is_empty()),
                        move || on_press(),
                    ))
            },
        ))
}

// ---- 办：周度办事体检卡

type CheckupTile = (
    &'static str,
    &'static str,
    fn(&WeeklyWorkCheckupView) -> String,
);

const CHECKUP_TILES: [CheckupTile; 7] = [
    ("tasks_done", "完成任务", |c| c.tasks_done.to_string()),
    ("outbox_approved", "外发批准", |c| {
        c.outbox_approved.to_string()
    }),
    ("outbox_edited", "本人改稿", |c| {
        c.outbox_edited.to_string()
    }),
    ("outbox_rejected", "外发拒绝", |c| {
        c.outbox_rejected.to_string()
    }),
    ("open_risks", "未结风险", |c| c.open_risks.to_string()),
    ("waiting_pending", "待定夺", |c| {
        c.waiting_pending.to_string()
    }),
    ("proactive", "今日主动 / 上限", |c| {
        format!("{} / {}", c.proactive_sent_today, c.daily_cap)
    }),
];

fn weekly_checkup_card(store: AppStore) -> impl IntoElement {
    life_block(
        "life-weekly-checkup-card",
        "周度办事体检",
        "近 7 天，只列事实",
        view()
            .gap_3()
            .child(
                text(life_text(store, |w| w.weekly_checkup.period_label.clone()))
                    .test_id("life-weekly-period")
                    .text_xs()
                    .tabular_nums()
                    .text_color(ui::muted_fg),
            )
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .children(CHECKUP_TILES.iter().map(move |&(key, label, value)| {
                        view()
                            .test_id(&format!("life-checkup-{key}"))
                            .min_w(px(112.0))
                            .flex_1()
                            .px_3()
                            .py_2()
                            .gap_1()
                            .rounded(ui::radius)
                            .border_1()
                            .border_color(ui::border_color)
                            .child(text(label).text_xs().text_color(ui::muted_fg))
                            .child(
                                text(move || {
                                    store.read(|app| {
                                        SharedString::from(
                                            app.life_workbench
                                                .as_ref()
                                                .map(|w| value(&w.weekly_checkup))
                                                .unwrap_or_default(),
                                        )
                                    })
                                })
                                .tabular_nums()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                            )
                    })),
            )
            .child(
                text(life_text(store, |w| w.weekly_checkup.summary_line.clone()))
                    .test_id("life-weekly-summary")
                    .text_sm()
                    .line_height(px(20.0))
                    .text_color(ui::fg),
            ),
    )
}

/// The overview's one-line way into 办: the week's summary, nothing to act on.
fn weekly_preview(store: AppStore, focus: Signal<Option<String>>) -> impl IntoElement {
    clickable_row(
        "life-weekly-preview",
        || false,
        move || focus.set(Some("do".to_owned())),
        view()
            .flex_row()
            .items_center()
            .gap_3()
            .px_4()
            .py_3()
            .rounded(ui::radius)
            .border_1()
            .border_color(ui::border_color)
            .child(
                text("本周办事体检")
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ui::fg),
            )
            .child(
                text(life_text(store, |w| w.weekly_checkup.summary_line.clone()))
                    .flex_1()
                    .min_w(px(0.0))
                    .number_of_lines(1)
                    .text_xs()
                    .text_color(ui::muted_fg),
            )
            .child(text("›").text_lg().text_color(ui::muted_fg)),
    )
}

// ---- 读：随手记 · 身体档案 · 个人时间线

fn life_notes_block(store: AppStore) -> impl IntoElement {
    let draft = signal(String::new());
    let submit = move || {
        let t = draft.get_untracked().trim().to_owned();
        if t.is_empty() {
            return;
        }
        if store.add_life_note(t, None, Some("desktop".into()), None) {
            draft.set(String::new());
        }
    };
    let notes = life_slice(store, |w| &w.life_notes);
    life_block(
        "life-notes",
        "3 秒随手记",
        "⌘⇧N 随处可记",
        view()
            .gap_2()
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(ime_input_field(
                        "life-note-input",
                        "记一句，只进你的个人时间线…",
                        || false,
                        move || draft.get(),
                        move |v| draft.set(v.to_owned()),
                        move |_| submit(),
                    ))
                    .child(action_button(
                        "life-note-submit-btn",
                        "记下",
                        true,
                        move || draft.with(|d| d.trim().is_empty()),
                        submit,
                    )),
            )
            .child(view().test_id("life-note-list").gap_1().child(each(
                move || {
                    let mut v = notes();
                    v.sort_by_key(|n| std::cmp::Reverse(n.ts));
                    v
                },
                |n: &LifeNoteView| n.id.clone(),
                move |row, _| {
                    let id = row.with(|n| n.id.clone());
                    view()
                        .test_id(&format!("life-note-{id}"))
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .py_1()
                        .border_t_1()
                        .border_color(ui::border_color)
                        .child(
                            text(move || row.with(|n| SharedString::from(n.text.clone())))
                                .flex_1()
                                .min_w(px(0.0))
                                .text_sm()
                                .text_color(ui::fg),
                        )
                        .child(muted_line(move || row.with(|n| stamp(store, n.ts))))
                },
            ))),
    )
}

fn body_entry_detail(e: &BodyEntryView) -> String {
    let mut parts = Vec::new();
    if let Some(m) = e.sleep_minutes {
        parts.push(format!("睡 {:.1} 小时", m as f32 / 60.0));
    }
    if let Some(l) = e.energy_level {
        parts.push(format!("精力 {l}/5"));
    }
    if let Some(s) = e.steps {
        parts.push(format!("{s} 步"));
    }
    parts.join(" · ")
}

fn body_block(store: AppStore) -> impl IntoElement {
    let summary = signal(String::new());
    let sleep = signal(String::new());
    let energy = signal("");
    let submit = move || {
        let s = summary.get_untracked().trim().to_owned();
        if s.is_empty() {
            return;
        }
        let sleep_minutes = parse_sleep_minutes(&sleep.get_untracked());
        let energy_level = energy.get_untracked().parse::<u8>().ok();
        if store.add_body_entry(
            None,
            BodyEntryKindView::DailySummary,
            s,
            sleep_minutes,
            energy_level,
            None,
            None,
        ) {
            summary.set(String::new());
            sleep.set(String::new());
            energy.set("");
        }
    };
    let entries = life_slice(store, |w| &w.body_entries);
    let decline = move || {
        store.read(|app| {
            app.life_workbench
                .as_ref()
                .and_then(|w| w.body_decline_hint.clone())
        })
    };
    life_block(
        "life-body",
        "身体档案",
        "一句话记今天的身体",
        view()
            .gap_2()
            .child(when(
                move || decline().is_some(),
                move || {
                    view()
                        .test_id("life-body-decline-hint")
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .px_3()
                        .py_2()
                        .rounded(ui::radius)
                        .bg(ui::status_pending_soft)
                        .child(
                            text(move || SharedString::from(decline().unwrap_or_default()))
                                .flex_1()
                                .min_w(px(0.0))
                                .text_sm()
                                .line_height(px(20.0))
                                .text_color(ui::fg),
                        )
                        .child(action_button(
                            "life-body-rest-btn",
                            "切至省心",
                            false,
                            || false,
                            move || store.set_water_level(true),
                        ))
                },
            ))
            .child(ime_input_field(
                "body-summary-input",
                "今天身体怎么样，一句就好",
                || false,
                move || summary.get(),
                move |v| summary.set(v.to_owned()),
                move |_| submit(),
            ))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(view().w(px(140.0)).child(ime_input_field(
                        "body-sleep-input",
                        "睡眠小时，如 7.5",
                        || false,
                        move || sleep.get(),
                        move |v| sleep.set(v.to_owned()),
                        move |_| submit(),
                    )))
                    .child(text("精力").text_xs().text_color(ui::muted_fg))
                    .child(segmented_control(
                        "body-energy-seg",
                        vec![("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("5", "5")],
                        move || energy.get(),
                        move |v| energy.set(v),
                    ))
                    .child(view().flex_1())
                    .child(action_button(
                        "body-submit-btn",
                        "记录",
                        true,
                        move || summary.with(|s| s.trim().is_empty()),
                        submit,
                    )),
            )
            .child(view().test_id("life-body-list").gap_1().child(each(
                entries,
                |e: &BodyEntryView| e.id.clone(),
                move |row, _| {
                    let id = row.with(|e| e.id.clone());
                    view()
                        .test_id(&format!("life-body-{id}"))
                        .gap_0p5()
                        .py_1()
                        .border_t_1()
                        .border_color(ui::border_color)
                        .child(body_line(move || {
                            row.with(|e| SharedString::from(format!("{} · {}", e.date, e.summary)))
                        }))
                        .child(when(
                            move || row.with(|e| !body_entry_detail(e).is_empty()),
                            move || {
                                muted_line(move || {
                                    row.with(|e| SharedString::from(body_entry_detail(e)))
                                })
                            },
                        ))
                },
            ))),
    )
}

fn timeline_block(store: AppStore) -> impl IntoElement {
    let items = life_slice(store, |w| &w.timeline);
    life_block(
        "life-timeline",
        "个人时间线",
        "随手记、身体、互参都汇在这里",
        view().test_id("life-timeline-list").gap_1().child(each(
            items,
            |t: &PersonalTimelineItemView| format!("{}:{}", t.kind, t.ref_id),
            move |row, _| {
                let ref_id = row.with(|t| t.ref_id.clone());
                view()
                    .test_id(&format!("life-timeline-{ref_id}"))
                    .flex_row()
                    .gap_3()
                    .py_1()
                    .border_t_1()
                    .border_color(ui::border_color)
                    .child(
                        text(move || row.with(|t| SharedString::from(t.kind.clone())))
                            .w(px(72.0))
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::muted_fg),
                    )
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap_0p5()
                            .child(body_line(move || {
                                row.with(|t| SharedString::from(t.title.clone()))
                            }))
                            .child(when(
                                move || row.with(|t| t.detail.is_some()),
                                move || {
                                    muted_line(move || {
                                        row.with(|t| {
                                            SharedString::from(t.detail.clone().unwrap_or_default())
                                        })
                                    })
                                },
                            )),
                    )
                    .child(muted_line(move || row.with(|t| stamp(store, t.ts))))
            },
        )),
    )
}

// ---- 参：离线六爻 · 单门解读账本 · 多视角互参

fn line_cell(width: f32, content: impl Fn() -> SharedString + 'static) -> impl IntoElement {
    text(content)
        .w(px(width))
        .text_xs()
        .tabular_nums()
        .text_color(ui::fg)
}

fn liuyao_line_row(line: ReadSignal<LiuyaoLineView>) -> impl IntoElement {
    let index = line.with(|l| l.index);
    view()
        .test_id(&format!("liuyao-line-{index}"))
        .flex_row()
        .items_center()
        .gap_2()
        .py_1()
        .border_t_1()
        .border_color(ui::border_color)
        .child(line_cell(44.0, move || {
            line.with(|l| SharedString::from(line_name(l.index)))
        }))
        .child(line_cell(44.0, move || {
            line.with(|l| SharedString::from(l.six_god.clone()))
        }))
        .child(line_cell(44.0, move || {
            line.with(|l| SharedString::from(l.six_relative.clone()))
        }))
        .child(line_cell(44.0, move || {
            line.with(|l| SharedString::from(l.stem_branch.clone()))
        }))
        .child(line_cell(56.0, move || {
            line.with(|l| SharedString::from(l.yao_kind.clone()))
        }))
        .child(line_cell(24.0, move || {
            line.with(|l| {
                SharedString::from(match (l.is_shi, l.is_ying) {
                    (true, _) => "世",
                    (_, true) => "应",
                    _ => "",
                })
            })
        }))
        .child(line_cell(24.0, move || {
            line.with(|l| SharedString::from(if l.moving { "动" } else { "" }))
        }))
}

fn liuyao_block(store: AppStore) -> impl IntoElement {
    let question = signal(String::new());
    let method = signal("time");
    let numbers = signal(String::new());
    let coins = signal(String::new());
    let ready = move || {
        !question.with(|q| q.trim().is_empty())
            && match method.get() {
                "numbers" => numbers.with(|n| parse_numbers(n).is_some()),
                "coins" => coins.with(|c| parse_coins(c).is_some()),
                _ => true,
            }
    };
    let cast = move || {
        let m = method.get_untracked();
        let q = question.get_untracked().trim().to_owned();
        let nums = (m == "numbers")
            .then(|| numbers.with_untracked(|n| parse_numbers(n)))
            .flatten();
        let cs = (m == "coins")
            .then(|| coins.with_untracked(|c| parse_coins(c)))
            .flatten();
        if q.is_empty() || (m == "numbers" && nums.is_none()) || (m == "coins" && cs.is_none()) {
            return;
        }
        if store.cast_liuyao_reading(q, m.to_owned(), nums, cs, None) {
            question.set(String::new());
        }
    };
    let last = move || store.read(|app| app.last_liuyao_cast.clone());
    life_block(
        "life-liuyao",
        "离线六爻起卦",
        "本机排盘，写入即冻结",
        view()
            .gap_2()
            .child(ime_input_field(
                "liuyao-question-input",
                "这次想看的一件具体的事",
                || false,
                move || question.get(),
                move |v| question.set(v.to_owned()),
                move |_| cast(),
            ))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(segmented_control(
                        "liuyao-method",
                        vec![("time", "时间"), ("numbers", "数字"), ("coins", "铜钱")],
                        move || method.get(),
                        move |v| method.set(v),
                    ))
                    .child(when(
                        move || method.get() == "numbers",
                        move || {
                            view().w(px(200.0)).child(ime_input_field(
                                "liuyao-numbers-input",
                                "三个正整数，如 3 8 5",
                                || false,
                                move || numbers.get(),
                                move |v| numbers.set(v.to_owned()),
                                move |_| cast(),
                            ))
                        },
                    ))
                    .child(when(
                        move || method.get() == "coins",
                        move || {
                            view().w(px(240.0)).child(ime_input_field(
                                "liuyao-coins-input",
                                "自下而上 6 爻，6/7/8/9",
                                || false,
                                move || coins.get(),
                                move |v| coins.set(v.to_owned()),
                                move |_| cast(),
                            ))
                        },
                    ))
                    .child(view().flex_1())
                    .child(action_button(
                        "liuyao-cast-btn",
                        "起卦",
                        true,
                        move || !ready(),
                        cast,
                    )),
            )
            .child(when(
                move || last().is_some(),
                move || {
                    let pick = move |f: fn(&ut_protocol::api::views::LiuyaoCastView) -> String| {
                        move || SharedString::from(last().map(|c| f(&c)).unwrap_or_default())
                    };
                    view()
                        .test_id("liuyao-result-card")
                        .gap_2()
                        .p_3()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .child(
                            text(pick(|c| match &c.transformed_name {
                                Some(t) => format!("{} → {}", c.primary_name, t),
                                None => c.primary_name.clone(),
                            }))
                            .test_id("liuyao-result-name")
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::fg),
                        )
                        .child(muted_line(pick(|c| {
                            format!("{} · {}", c.palace, c.element)
                        })))
                        .child(muted_line(pick(|c| {
                            format!(
                                "{}月 {}日 · 旬空 {}",
                                c.month_branch, c.day_stem_branch, c.void_branches
                            )
                        })))
                        .child(view().child(each(
                            move || {
                                let mut lines = last().map(|c| c.lines).unwrap_or_default();
                                // Read top-down, as the hexagram is drawn.
                                lines.sort_by_key(|l| std::cmp::Reverse(l.index));
                                lines
                            },
                            |l: &LiuyaoLineView| l.index,
                            move |line, _| liuyao_line_row(line),
                        )))
                },
            )),
    )
}

fn reading_card(store: AppStore, row: ReadSignal<ReadingView>) -> impl IntoElement {
    let id = row.with(|r| r.id.clone());
    let revisits = move || row.with(|r| r.revisits.clone());
    view()
        .test_id(&format!("life-reading-{id}"))
        .gap_2()
        .py_2()
        .border_t_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    text(move || row.with(|r| SharedString::from(r.question.clone())))
                        .flex_1()
                        .min_w(px(0.0))
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::fg),
                )
                .child(muted_line(move || row.with(|r| stamp(store, r.ts)))),
        )
        .child(frozen_field("卦象", move || {
            row.with(|r| r.reading_ref.clone().unwrap_or_default())
        }))
        .child(frozen_field("解读", move || {
            row.with(|r| r.claim.clone())
        }))
        .child(frozen_field("留意", move || {
            row.with(|r| r.look_for.clone())
        }))
        .child(revisit_history(
            store,
            format!("reading-{id}-revisits"),
            revisits,
        ))
        .child(revisit_form(
            format!("reading-{id}"),
            move |feeling, words| {
                store.revisit_reading(row.with(|r| r.id.clone()), feeling, words)
            },
        ))
}

fn readings_block(store: AppStore) -> impl IntoElement {
    let readings = life_slice(store, |w| &w.readings);
    life_block(
        "life-readings",
        "单门解读账本",
        "原文冻结，只追加回看",
        view()
            .child(when(
                move || readings().is_empty(),
                || muted_line("还没有解读。"),
            ))
            .child(each(
                readings,
                |r: &ReadingView| r.id.clone(),
                move |row, _| reading_card(store, row),
            )),
    )
}

fn crosscheck_card(store: AppStore, row: ReadSignal<CrosscheckView>) -> impl IntoElement {
    let id = row.with(|x| x.id.clone());
    let revisits = move || row.with(|x| x.revisits.clone());
    view()
        .test_id(&format!("life-crosscheck-{id}"))
        .gap_2()
        .py_2()
        .border_t_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    text(move || row.with(|x| SharedString::from(x.question.clone())))
                        .flex_1()
                        .min_w(px(0.0))
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::fg),
                )
                .child(muted_line(move || row.with(|x| stamp(store, x.ts)))),
        )
        // Divergences and blind spots lead: the mismatch is what a crosscheck is for.
        .child(
            view()
                .gap_1()
                .pl_3()
                .border_l_1()
                .border_color(ui::status_pending_color)
                .child(frozen_field("分歧", move || {
                    row.with(|x| x.divergences.clone())
                }))
                .child(frozen_field("盲点", move || {
                    row.with(|x| x.blind_spots.clone())
                })),
        )
        .child(frozen_field("一致", move || {
            row.with(|x| x.agreements.clone())
        }))
        .child(frozen_field("建议", move || {
            row.with(|x| x.suggestion.clone())
        }))
        .child(revisit_history(
            store,
            format!("crosscheck-{id}-revisits"),
            revisits,
        ))
        .child(revisit_form(
            format!("crosscheck-{id}"),
            move |feeling, words| {
                store.revisit_crosscheck(row.with(|x| x.id.clone()), feeling, words)
            },
        ))
}

fn crosscheck_form(store: AppStore) -> impl IntoElement {
    let open = signal(false);
    let question = signal(String::new());
    let facts = signal(String::new());
    let mine = signal(String::new());
    let agree = signal(String::new());
    let diverge = signal(String::new());
    let blind = signal(String::new());
    let suggest = signal(String::new());
    let submit = move || {
        let q = question.get_untracked().trim().to_owned();
        if q.is_empty() {
            return;
        }
        let opt = |s: Signal<String>| {
            let v = s.get_untracked().trim().to_owned();
            (!v.is_empty()).then_some(v)
        };
        let take = |s: Signal<String>| s.get_untracked().trim().to_owned();
        let sources = CrosscheckSourcesView {
            facts: opt(facts),
            owner_words: opt(mine),
            ..CrosscheckSourcesView::default()
        };
        if store.create_crosscheck(
            "matter".to_owned(),
            q,
            sources,
            take(agree),
            take(diverge),
            take(blind),
            take(suggest),
        ) {
            for s in [question, facts, mine, agree, diverge, blind, suggest] {
                s.set(String::new());
            }
            open.set(false);
        }
    };
    let field = move |id: &'static str, placeholder: &'static str, sig: Signal<String>| {
        text_field(
            id,
            placeholder,
            false,
            move || sig.get(),
            move |v| sig.set(v.to_owned()),
        )
    };
    view()
        .gap_2()
        .child(view().flex_row().child(quiet_button(
            "crosscheck-new-toggle",
            move || SharedString::from(if open.get() { "收起" } else { "新建互参" }),
            move || open.get(),
            || false,
            move || open.update(|o| *o = !*o),
        )))
        .child(when(
            move || open.get(),
            move || {
                view()
                    .test_id("crosscheck-form")
                    .gap_2()
                    .child(field(
                        "crosscheck-question-input",
                        "要互参的一件事",
                        question,
                    ))
                    .child(field("crosscheck-facts-input", "事实（可空）", facts))
                    .child(field(
                        "crosscheck-owner-input",
                        "你自己的感受（可空）",
                        mine,
                    ))
                    .child(field("crosscheck-agree-input", "几方一致的地方", agree))
                    .child(field("crosscheck-diverge-input", "对不上的地方", diverge))
                    .child(field("crosscheck-blind-input", "盲点", blind))
                    .child(field("crosscheck-suggest-input", "建议", suggest))
                    .child(view().flex_row().justify_end().child(action_button(
                        "crosscheck-create-btn",
                        "写入互参",
                        true,
                        move || question.with(|q| q.trim().is_empty()),
                        submit,
                    )))
            },
        ))
}

fn crosschecks_block(store: AppStore) -> impl IntoElement {
    let list = life_slice(store, |w| &w.crosschecks);
    life_block(
        "life-crosschecks",
        "多视角互参",
        "手头有什么参什么，先看对不上的",
        view().gap_2().child(crosscheck_form(store)).child(each(
            list,
            |x: &CrosscheckView| x.id.clone(),
            move |row, _| crosscheck_card(store, row),
        )),
    )
}

// ---- 觉：前瞻账本 · 个人复盘

fn outlook_item_row(
    store: AppStore,
    outlook: ReadSignal<OutlookView>,
    item: ReadSignal<(usize, OutlookItemView)>,
) -> impl IntoElement {
    let oid = outlook.with(|o| o.id.clone());
    let index = item.with(|(i, _)| *i);
    let revisits = move || item.with(|(_, it)| it.revisits.clone());
    view()
        .test_id(&format!("life-outlook-{oid}-item-{index}"))
        .gap_1p5()
        .pl_3()
        .border_l_1()
        .border_color(ui::border_color)
        .child(body_line(move || {
            item.with(|(_, it)| SharedString::from(it.text.clone()))
        }))
        .child(when(
            move || item.with(|(_, it)| !it.look_for.trim().is_empty()),
            move || {
                muted_line(move || {
                    item.with(|(_, it)| SharedString::from(format!("留意：{}", it.look_for)))
                })
            },
        ))
        .child(revisit_history(
            store,
            format!("outlook-{oid}-{index}-revisits"),
            revisits,
        ))
        .child(revisit_form(
            format!("outlook-{oid}-{index}"),
            move |feeling, words| {
                let id = outlook.with(|o| o.id.clone());
                let i = item.with(|(i, _)| *i as u32);
                store.revisit_outlook(id, Some(i), feeling, words)
            },
        ))
}

fn outlook_card(store: AppStore, row: ReadSignal<OutlookView>) -> impl IntoElement {
    let id = row.with(|o| o.id.clone());
    view()
        .test_id(&format!("life-outlook-{id}"))
        .gap_2()
        .py_2()
        .border_t_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(pill_badge(
                    move || row.with(|o| SharedString::from(horizon_label(o.horizon))),
                    false,
                ))
                .child(
                    text(move || row.with(|o| SharedString::from(o.period.clone())))
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .tabular_nums()
                        .text_color(ui::fg),
                )
                .child(
                    text(move || row.with(|o| SharedString::from(o.intention_words.clone())))
                        .flex_1()
                        .min_w(px(0.0))
                        .text_xs()
                        .text_color(ui::muted_fg),
                ),
        )
        .child(each(
            move || row.with(|o| o.items.iter().cloned().enumerate().collect::<Vec<_>>()),
            |(i, _): &(usize, OutlookItemView)| *i,
            move |item, _| outlook_item_row(store, row, item),
        ))
}

fn outlooks_block(store: AppStore) -> impl IntoElement {
    let horizon = signal("week");
    let period = signal(String::new());
    let intention = signal(String::new());
    let item_text = signal(String::new());
    let look_for = signal(String::new());
    let submit = move || {
        let p = period.get_untracked().trim().to_owned();
        let t = item_text.get_untracked().trim().to_owned();
        if p.is_empty() || t.is_empty() {
            return;
        }
        let h = match horizon.get_untracked() {
            "day" => OutlookHorizonView::Day,
            "month" => OutlookHorizonView::Month,
            _ => OutlookHorizonView::Week,
        };
        let item = OutlookItemView {
            text: t,
            why_refs: Vec::new(),
            look_for: look_for.get_untracked().trim().to_owned(),
            revisit_at: None,
            owner_words: None,
            feeling: None,
            revisits: Vec::new(),
        };
        if store.create_outlook(
            h,
            p,
            intention.get_untracked().trim().to_owned(),
            vec![item],
            Vec::new(),
        ) {
            for s in [period, intention, item_text, look_for] {
                s.set(String::new());
            }
        }
    };
    let list = life_slice(store, |w| &w.outlooks);
    life_block(
        "life-outlooks",
        "前瞻账本",
        "分寸：日 ≤ 1 条 · 周 / 月 ≤ 3 条",
        view()
            .gap_2()
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(segmented_control(
                        "outlook-horizon",
                        vec![("day", "日"), ("week", "周"), ("month", "月")],
                        move || horizon.get(),
                        move |v| horizon.set(v),
                    ))
                    .child(view().w(px(160.0)).child(ime_input_field(
                        "outlook-period-input",
                        "时段，如 2026-W51",
                        || false,
                        move || period.get(),
                        move |v| period.set(v.to_owned()),
                        move |_| submit(),
                    )))
                    .child(view().flex_1().min_w(px(180.0)).child(ime_input_field(
                        "outlook-intention-input",
                        "这段时间的心意（可空）",
                        || false,
                        move || intention.get(),
                        move |v| intention.set(v.to_owned()),
                        move |_| submit(),
                    ))),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(ime_input_field(
                        "outlook-item-input",
                        "一条前瞻",
                        || false,
                        move || item_text.get(),
                        move |v| item_text.set(v.to_owned()),
                        move |_| submit(),
                    ))
                    .child(ime_input_field(
                        "outlook-lookfor-input",
                        "到时留意什么",
                        || false,
                        move || look_for.get(),
                        move |v| look_for.set(v.to_owned()),
                        move |_| submit(),
                    ))
                    .child(action_button(
                        "outlook-create-btn",
                        "写入前瞻",
                        true,
                        move || {
                            period.with(|p| p.trim().is_empty())
                                || item_text.with(|t| t.trim().is_empty())
                        },
                        submit,
                    )),
            )
            .child(each(
                list,
                |o: &OutlookView| o.id.clone(),
                move |row, _| outlook_card(store, row),
            )),
    )
}

fn reviews_block(store: AppStore) -> impl IntoElement {
    let kind = signal("weekly");
    let period = signal(String::new());
    let reflection = signal(String::new());
    let submit = move || {
        let p = period.get_untracked().trim().to_owned();
        let r = reflection.get_untracked().trim().to_owned();
        if p.is_empty() || r.is_empty() {
            return;
        }
        let k = match kind.get_untracked() {
            "daily" => PersonalReviewKindView::Daily,
            "monthly" => PersonalReviewKindView::Monthly,
            _ => PersonalReviewKindView::Weekly,
        };
        if store.submit_personal_review(None, k, p, None, Some(r), None) {
            period.set(String::new());
            reflection.set(String::new());
        }
    };
    let list = life_slice(store, |w| &w.personal_reviews);
    life_block(
        "life-reviews",
        "个人复盘",
        "你的原话落档，AI 不代写",
        view()
            .gap_2()
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(segmented_control(
                        "review-kind",
                        vec![("daily", "日"), ("weekly", "周"), ("monthly", "月")],
                        move || kind.get(),
                        move |v| kind.set(v),
                    ))
                    .child(view().w(px(160.0)).child(ime_input_field(
                        "review-period-input",
                        "时段，如 2026-W50",
                        || false,
                        move || period.get(),
                        move |v| period.set(v.to_owned()),
                        move |_| submit(),
                    ))),
            )
            .child(text_field(
                "review-reflection-input",
                "这段时间，你自己怎么看",
                true,
                move || reflection.get(),
                move |v| reflection.set(v.to_owned()),
            ))
            .child(view().flex_row().justify_end().child(action_button(
                "review-submit-btn",
                "落档",
                true,
                move || {
                    period.with(|p| p.trim().is_empty()) || reflection.with(|r| r.trim().is_empty())
                },
                submit,
            )))
            .child(view().test_id("life-review-list").child(each(
                list,
                |r: &PersonalReviewView| r.id.clone(),
                move |row, _| {
                    let id = row.with(|r| r.id.clone());
                    view()
                        .test_id(&format!("life-review-{id}"))
                        .gap_1()
                        .py_2()
                        .border_t_1()
                        .border_color(ui::border_color)
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(
                                    text(move || {
                                        row.with(|r| {
                                            SharedString::from(format!(
                                                "{} · {}",
                                                review_kind_label(r.kind),
                                                r.period
                                            ))
                                        })
                                    })
                                    .flex_1()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .tabular_nums()
                                    .text_color(ui::fg),
                                )
                                .child(pill_badge(
                                    move || {
                                        row.with(|r| {
                                            SharedString::from(review_status_label(r.status))
                                        })
                                    },
                                    false,
                                )),
                        )
                        .child(frozen_field("事实", move || {
                            row.with(|r| r.draft_facts.clone())
                        }))
                        .child(frozen_field("原话", move || {
                            row.with(|r| r.owner_reflection.clone().unwrap_or_default())
                        }))
                },
            ))),
    )
}

// ---- 改：谁先看见 · 省心「养」 · 习气与节律

fn noticing_mirror(store: AppStore) -> impl IntoElement {
    view()
        .test_id("life-noticing-mirror")
        .px_4()
        .py_3()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::border_color)
        .child(
            text(move || {
                store.read(|app| {
                    let (a, b) = app
                        .life_workbench
                        .as_ref()
                        .map(|w| (w.noticings_month_owner_first, w.noticings_month_total))
                        .unwrap_or_default();
                    SharedString::from(format!("近 30 天有 {a} / {b} 条是你先看见的"))
                })
            })
            .text_sm()
            .text_color(ui::fg),
        )
}

fn rest_nourish_block(store: AppStore) -> impl IntoElement {
    let cards = life_slice(store, |w| &w.rest_nourish_cards);
    when(
        move || !cards().is_empty(),
        move || {
            view()
                .test_id("life-rest-nourish")
                .gap_1()
                .px_4()
                .py_3()
                .rounded(ui::radius)
                .bg(ui::status_online_soft)
                .child(section_label("省心时先做的「养」"))
                .child(each(
                    cards,
                    |c: &SelfItemView| c.id.clone(),
                    move |row, _| {
                        view()
                            .gap_0p5()
                            .child(body_line(move || {
                                row.with(|c| SharedString::from(c.title.clone()))
                            }))
                            .child(when(
                                move || row.with(|c| c.owner_words.is_some()),
                                move || {
                                    muted_line(move || {
                                        row.with(|c| {
                                            SharedString::from(
                                                c.owner_words.clone().unwrap_or_default(),
                                            )
                                        })
                                    })
                                },
                            ))
                    },
                ))
        },
    )
}

fn self_item_row(store: AppStore, row: ReadSignal<SelfItemView>) -> impl IntoElement {
    let id = row.with(|s| s.id.clone());
    let status = move || row.with(|s| s.status);
    let set_status = move |next: SelfItemStatusView| {
        let (sid, kind, polarity, title, detail) = row.with(|s| {
            (
                s.id.clone(),
                s.kind,
                s.polarity,
                s.title.clone(),
                s.detail.clone(),
            )
        });
        store.save_self_item(Some(sid), kind, polarity, title, detail, Some(next), None);
    };
    let noticing = move |first_by_owner: bool| {
        store.record_noticing(
            row.with(|s| s.id.clone()),
            first_by_owner,
            false,
            None,
            None,
        );
    };
    view()
        .test_id(&format!("self-item-{id}"))
        .gap_1p5()
        .py_2()
        .border_t_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    text(move || row.with(|s| SharedString::from(polarity_label(s.polarity))))
                        .test_id(&format!("self-item-polarity-{id}"))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || match row.with(|s| s.polarity) {
                            SelfItemPolarityView::Drain => ui::status_pending_color(),
                            SelfItemPolarityView::Nourish => ui::status_online_color(),
                            SelfItemPolarityView::Neutral => ui::muted_fg(),
                        }),
                )
                .child(
                    text(move || row.with(|s| SharedString::from(s.title.clone())))
                        .flex_1()
                        .min_w(px(0.0))
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::fg),
                )
                .child(muted_line(move || {
                    row.with(|s| SharedString::from(kind_label(s.kind)))
                }))
                .child(
                    view()
                        .test_id(&format!("self-item-status-{id}"))
                        .child(pill_badge(
                            move || row.with(|s| SharedString::from(self_status_label(s.status))),
                            false,
                        )),
                ),
        )
        .child(when(
            move || row.with(|s| !s.detail.trim().is_empty()),
            move || muted_line(move || row.with(|s| SharedString::from(s.detail.clone()))),
        ))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(
                    text(move || {
                        row.with(|s| {
                            SharedString::from(format!(
                                "本人先看见 {} · AI 提及 {}",
                                s.owner_first_count, s.agent_first_count
                            ))
                        })
                    })
                    .test_id(&format!("self-item-counts-{id}"))
                    .flex_1()
                    .min_w(px(0.0))
                    .text_xs()
                    .tabular_nums()
                    .text_color(ui::muted_fg),
                )
                .child(when(move || status() != SelfItemStatusView::Dropped, {
                    let id = id.clone();
                    move || {
                        view()
                            .flex_row()
                            .gap_1()
                            .child(quiet_button(
                                &format!("noticing-owner-{id}"),
                                "我先看见",
                                || false,
                                || false,
                                move || noticing(true),
                            ))
                            .child(quiet_button(
                                &format!("noticing-agent-{id}"),
                                "AI 先提",
                                || false,
                                || false,
                                move || noticing(false),
                            ))
                    }
                }))
                .child(when(
                    move || {
                        matches!(
                            status(),
                            SelfItemStatusView::Candidate
                                | SelfItemStatusView::Conflicted
                                | SelfItemStatusView::Faded
                        )
                    },
                    {
                        let id = id.clone();
                        move || {
                            quiet_button(
                                &format!("self-item-confirm-{id}"),
                                "认可",
                                || false,
                                || false,
                                move || set_status(SelfItemStatusView::Confirmed),
                            )
                        }
                    },
                ))
                .child(when(
                    move || {
                        matches!(
                            status(),
                            SelfItemStatusView::Dropped | SelfItemStatusView::SeeOff
                        )
                    },
                    {
                        let id = id.clone();
                        move || {
                            quiet_button(
                                &format!("self-item-restore-{id}"),
                                "恢复",
                                || false,
                                || false,
                                move || set_status(SelfItemStatusView::Confirmed),
                            )
                        }
                    },
                ))
                .child(when(move || status() != SelfItemStatusView::Dropped, {
                    let id = id.clone();
                    move || {
                        quiet_button(
                            &format!("self-item-drop-{id}"),
                            "放下",
                            || false,
                            || false,
                            move || set_status(SelfItemStatusView::Dropped),
                        )
                    }
                })),
        )
}

fn self_items_block(store: AppStore) -> impl IntoElement {
    let kind = signal("habit");
    let polarity = signal("drain");
    let title = signal(String::new());
    let detail = signal(String::new());
    let submit = move || {
        let t = title.get_untracked().trim().to_owned();
        if t.is_empty() {
            return;
        }
        let k = if kind.get_untracked() == "rhythm" {
            SelfItemKindView::Rhythm
        } else {
            SelfItemKindView::Habit
        };
        let p = match polarity.get_untracked() {
            "nourish" => SelfItemPolarityView::Nourish,
            "neutral" => SelfItemPolarityView::Neutral,
            _ => SelfItemPolarityView::Drain,
        };
        let d = detail.get_untracked().trim().to_owned();
        if store.save_self_item(None, k, p, t, d, None, None) {
            title.set(String::new());
            detail.set(String::new());
        }
    };
    let list = life_slice(store, |w| &w.self_items);
    life_block(
        "life-self-items",
        "习气与节律",
        "只记行为与时间，不贴标签",
        view()
            .gap_2()
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(segmented_control(
                        "self-item-kind",
                        vec![("habit", "习气"), ("rhythm", "节律")],
                        move || kind.get(),
                        move |v| kind.set(v),
                    ))
                    .child(segmented_control(
                        "self-item-polarity",
                        vec![("drain", "耗"), ("nourish", "养"), ("neutral", "中性")],
                        move || polarity.get(),
                        move |v| polarity.set(v),
                    )),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(ime_input_field(
                        "self-item-title-input",
                        "一句话描述这个习气或节律",
                        || false,
                        move || title.get(),
                        move |v| title.set(v.to_owned()),
                        move |_| submit(),
                    ))
                    .child(ime_input_field(
                        "self-item-detail-input",
                        "什么时候、什么情形（可空）",
                        || false,
                        move || detail.get(),
                        move |v| detail.set(v.to_owned()),
                        move |_| submit(),
                    ))
                    .child(action_button(
                        "self-item-save-btn",
                        "记下",
                        true,
                        move || title.with(|t| t.trim().is_empty()),
                        submit,
                    )),
            )
            .child(view().test_id("life-self-item-list").child(each(
                list,
                |s: &SelfItemView| s.id.clone(),
                move |row, _| self_item_row(store, row),
            ))),
    )
}

fn ring_dialogue_prompt(ring: &'static str) -> (&'static str, &'static str) {
    match ring {
        "do" => (
            "平时在主对话里随口派活、起局或收口，这里只安静呈现近 7 天事实。",
            "看看本周办事节奏，有没有该起局或收口的事？",
        ),
        "read" => (
            "不需要专门打卡：在主对话里随口说身体状态或感受，会自动沉淀到这里。",
            "帮我回顾一下最近的随手记、身体状态和时间线节奏。",
        ),
        "cross" => (
            "把事实、感受、身体和镜头放在一起对照，最值钱的是看清哪里对不上。",
            "结合最近的事实、我的感受和镜头视角，帮我做一次多视角互参。",
        ),
        "aware" => (
            "复盘是一场对话，不是表单；周日与月末会在主对话轻轻起头，不想聊就不追。",
            "我们聊聊这阵子的复盘，也顺便看看接下来的前瞻。",
        ),
        _ => (
            "习气与节律会在对话和夜间沉淀里慢慢浮出来，由你认了才算、连三次自己先看见就送一程。",
            "对照最近的对话和记录，看看有哪些习气、节律或功课值得留意？",
        ),
    }
}

fn ring_dialogue_bar(store: AppStore, ring: &'static str) -> impl IntoElement {
    let (hint, starter) = ring_dialogue_prompt(ring);
    view()
        .test_id(&format!("life-dialogue-bar-{ring}"))
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap_3()
        .px_4()
        .py_3()
        .rounded(px(ui::tokens::CORNER_GROUP))
        .border_curve(BorderCurve::Continuous)
        .bg(ui::tokens::settings_card_fill)
        .child(
            text(hint)
                .flex_1()
                .min_w(px(200.0))
                .text_xs()
                .line_height(px(18.0))
                .text_color(ui::muted_fg),
        )
        .child(action_button(
            &format!("life-chat-{ring}"),
            "在主对话里聊",
            false,
            || false,
            move || {
                store.open_main_chat();
                store.set_composer_draft(starter.to_owned());
            },
        ))
}

/// The focused ring's workbench under its card; waits quietly for the first load.
fn life_panel(store: AppStore, ring: &'static str) -> impl IntoElement {
    let loaded = move || store.read(|app| app.life_workbench.is_some());
    let loading = move || store.read(|app| app.life_workbench_loading);
    view()
        .test_id(&format!("life-panel-{ring}"))
        .gap_3()
        .child(ring_dialogue_bar(store, ring))
        .child(when(
            move || !loaded() && loading(),
            || empty_state("正在载入…"),
        ))
        .child(when(
            move || !loaded() && !loading(),
            || empty_state("暂时没有可显示的内容，可点「刷新」重试。"),
        ))
        .child(when(loaded, move || {
            let body = view().gap_3();
            match ring {
                "do" => body.child(weekly_checkup_card(store)),
                "read" => body
                    .child(life_notes_block(store))
                    .child(body_block(store))
                    .child(timeline_block(store)),
                "cross" => body
                    .child(liuyao_block(store))
                    .child(readings_block(store))
                    .child(crosschecks_block(store)),
                "aware" => body
                    .child(outlooks_block(store))
                    .child(reviews_block(store)),
                _ => body
                    .child(noticing_mirror(store))
                    .child(rest_nourish_block(store))
                    .child(self_items_block(store)),
            }
        }))
}

const LIFE_RINGS: [&str; 5] = ["do", "read", "cross", "aware", "change"];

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
    let connected_hub = computed(move || {
        store.read(|app| {
            app.session
                .connection
                .state()
                .is_connected()
                .then(|| app.session.store.hub_id.0.clone())
        })
    });
    let failed = computed(move || store.read(|app| app.five_rings_error.is_some()));
    // Auto-refresh once a live connection settles (or switches hub) if Five Rings is empty.
    effect(move || {
        if connected_hub.get().is_some()
            && store.read_untracked(|app| {
                app.five_rings.is_none()
                    && !app.five_rings_loading
                    && app.five_rings_error.is_none()
            })
        {
            store.refresh_five_rings();
        }
    });
    // Same for the life workbench: keyed by connected `hub_id` so switching from connected Hub A
    // to connected Hub B via the pairing modal triggers one load per hub without retry-looping.
    let life_tried_hub = signal(None::<String>);
    effect(move || {
        let Some(hub_id) = connected_hub.get() else {
            life_tried_hub.set(None);
            return;
        };
        if life_tried_hub.with_untracked(|tried| tried.as_deref() != Some(hub_id.as_str()))
            && store
                .read_untracked(|app| app.life_workbench.is_none() && !app.life_workbench_loading)
        {
            life_tried_hub.set(Some(hub_id));
            store.refresh_life_workbench(Some(LIFE_LIMIT));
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
                            text("办 · 读 · 参 · 觉 · 改 — 在日常对话中自然沉淀，随时回头照见")
                                .text_sm()
                                .text_color(ui::muted_fg),
                        ),
                )
                .child(action_button(
                    "five-rings-open-chat-btn",
                    "去主对话聊聊",
                    false,
                    || false,
                    move || store.open_main_chat(),
                ))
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
                    move || {
                        store.refresh_five_rings();
                        store.refresh_life_workbench(Some(LIFE_LIMIT));
                    },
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
                    ))
                    .child(when(
                        move || {
                            connected.get()
                                && focus.with(Option::is_none)
                                && store.read(|app| app.life_workbench.is_some())
                        },
                        move || weekly_preview(store, focus),
                    ))
                    .children(LIFE_RINGS.map(|ring| {
                        when(
                            move || {
                                connected.get() && focus.with(|f| f.as_deref() == Some(ring))
                            },
                            move || life_panel(store, ring),
                        )
                    })),
            ),
        )
        .into_element()
}
