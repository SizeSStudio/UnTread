//! Dedicated Settings workspace, modelled on T3 Code's `SettingsSidebarNav` +
//! `SettingsPageContainer`: a left rail (back, live search, four grouped section lists) beside a
//! scrollable surface of quiet hairline cards, one per section.

use nsh_core::{platform::Os, prelude::*};
use ut_client::app_state::{
    AGENT_PRESET_DEFAULT, AgentModelGroup, DESKTOP_SHORTCUTS, SettingsGroup, SettingsSection,
    THINKING_DEFAULT, agent_spec_from_value, format_clock, format_day_label, format_kb_engine,
    format_role_binding, format_role_name, local_day, thinking_label, thinking_levels_for,
};
use ut_client::local_updater::{
    LocalUpdateCommit, LocalUpdatePhase, component_label, is_concrete_sha, short_sha,
};
use ut_client::preferences::{
    FontScale, LocalUpdateMode, NotificationMode, SendShortcut, ThemeMode,
};
use ut_protocol::api::project::{NodeKeyword, NodeSel};
use ut_protocol::api::roles::{AgentChoice, RoleBinding};
use ut_protocol::api::types::{LaneId, ProjectId, RoleName};
use ut_protocol::api::views::{
    BotOutboundRuleView, BrowserMcpEntryView, BrowserMcpStatusView, ChannelKind, DreamRunView,
    ExternalSourceStatusView, FeishuObserverStatusView, FeishuSettingsView, GitSourcePatch,
    GitSourceSettingView, GitlabRepoView, HubSettingsPatch, HubSettingsView, KnownFeishuChatView,
    LearnedItemView, LearnedKindView, LearnedStatusView, LearningDomainView, MailAccountPatch,
    MailSourceSettingView, PluginSourcePatch, PluginSourceSettingView, RuleCandidateView,
    RuleDecision, ScheduledJobView, WaterLevelMode, WaterLevelView,
};

use crate::store::{AppStore, SOUL_SETTINGS_SECTION};
use crate::ui::{
    self,
    controls::{
        MenuOption, action_button, empty_state, eyebrow_text, filter_pill, ime_input_field,
        kbd_badge, menu_select, pill_badge, quiet_button, segmented_control, settings_group,
        settings_row, status_dot, toggle_switch,
    },
    icons::{Icon, icon},
};
use crate::views::{
    assist::skills_panel_with_footer, pairing::pairing_panel, seat::seat_panel,
};

/// Width of the settings rail (T3 Code's settings sidebar is ~220 pt).
const RAIL_WIDTH: f32 = 220.0;
/// Readable measure of the settings surface.
const CONTENT_MAX_WIDTH: f32 = 760.0;

/// Timeline time zones offered in 通用 (`None` = the UTC+8 default).
const TIMEZONE_CHOICES: [(Option<i32>, &str); 7] = [
    (None, "UTC+8 东八区（默认）"),
    (Some(0), "UTC+0 协调世界时"),
    (Some(60), "UTC+1 中欧"),
    (Some(540), "UTC+9 东九区"),
    (Some(600), "UTC+10 东十区"),
    (Some(-300), "UTC-5 美东"),
    (Some(-480), "UTC-8 美西"),
];
const TIMEZONE_DEFAULT_VALUE: &str = "default";

/// Extra search words for 技能与 MCP: the browser collaboration group lives there.
const BROWSER_SEARCH_TERMS: [&str; 8] = [
    "浏览器协作",
    "browser mcp",
    "浏览器",
    "browser",
    "mcp",
    "playwright",
    "chrome",
    "自动化",
];

/// Extra search words for the soul groups (水位、学到的、夜间记忆沉淀), which live in 通用.
const SOUL_SEARCH_TERMS: [&str; 12] = [
    "水位",
    "省心",
    "提醒节奏",
    "学到的",
    "风格",
    "记忆",
    "遗忘",
    "沉淀",
    "dream",
    "规则候选",
    "长期规则",
    "每日复盘",
];

/// Extra search words for Diagnostics & Local Auto-Update (`SettingsSection::Diagnostics`).
const UPDATE_SEARCH_TERMS: [&str; 9] = [
    "更新",
    "自动更新",
    "update",
    "main",
    "版本",
    "升级",
    "commit",
    "重启",
    "检查更新",
];

/// [`SettingsSection::search`] plus the browser words (技能与 MCP), soul words (通用), and update words (诊断).
fn settings_matches(query: &str) -> Vec<SettingsSection> {
    let mut found = SettingsSection::search(query);
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return found;
    }
    let extra = [
        (SettingsSection::Skills, &BROWSER_SEARCH_TERMS[..]),
        (SOUL_SETTINGS_SECTION, &SOUL_SEARCH_TERMS[..]),
        (SettingsSection::Diagnostics, &UPDATE_SEARCH_TERMS[..]),
    ];
    for (section, terms) in extra {
        if !found.contains(&section) && terms.iter().any(|t| t.to_lowercase().contains(&q)) {
            found.push(section);
        }
    }
    found.sort_by_key(|s| SettingsSection::ALL.iter().position(|a| a == s));
    found
}

/// Shortcut table order.
const SHORTCUT_CATEGORIES: [&str; 3] = ["导航", "对话与输入", "系统"];

pub(crate) fn settings_view(store: AppStore) -> impl IntoElement {
    let section = computed(move || store.read(|app| app.settings_section));
    view()
        .test_id("settings-view")
        .flex_1()
        .flex_row()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .child(settings_rail(store, section))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(settings_header(store, section))
                .child(settings_body(store, section)),
        )
}

// ---------------------------------------------------------------- Rail

fn settings_rail(store: AppStore, section: Memo<SettingsSection>) -> impl IntoElement {
    let matches = computed(move || store.read(|app| settings_matches(&app.settings_search)));
    view()
        .test_id("settings-rail")
        .w(px(RAIL_WIDTH))
        .flex_shrink_0()
        .bg(ui::sidebar_bg)
        .border_r_1()
        .border_color(ui::border_color)
        .child(
            view()
                .px_3()
                .pt_3()
                .pb_2()
                .gap_2()
                .child(button_row(
                    "settings-back-btn",
                    "返回工作台（Esc）",
                    move || store.close_settings(),
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px_2()
                        .py_1p5()
                        .child(
                            text("← 返回工作台")
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::fg),
                        )
                        .child(kbd_badge("Esc")),
                ))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(icon(Icon::Search, 13.0, ui::muted_fg))
                        .child(ime_input_field(
                            "settings-search-input",
                            "搜索设置…",
                            || false,
                            move || store.read(|app| app.settings_search.clone()),
                            move |v| store.set_settings_search(v.to_owned()),
                            move |_| {
                                // Enter jumps to the first match.
                                if let Some(first) = matches.with_untracked(|m| m.first().copied())
                                {
                                    store.set_settings_section(first);
                                }
                            },
                        )),
                ),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .px_3()
                    .pb_4()
                    .gap_3()
                    .children(SettingsGroup::ALL.into_iter().map(move |group| {
                        let visible =
                            move || matches.with(|m| m.iter().any(|s| s.group() == group));
                        when(visible, move || nav_group(store, section, matches, group))
                    }))
                    .child(when(
                        move || matches.with(Vec::is_empty),
                        || {
                            text("没有匹配的设置")
                                .test_id("settings-search-empty")
                                .px_2()
                                .text_xs()
                                .text_color(ui::muted_fg)
                        },
                    )),
            ),
        )
}

fn nav_group(
    store: AppStore,
    section: Memo<SettingsSection>,
    matches: Memo<Vec<SettingsSection>>,
    group: SettingsGroup,
) -> impl IntoElement {
    view()
        .gap_0p5()
        .child(
            text(group.label())
                .px_2()
                .pb_0p5()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::muted_fg),
        )
        .children(
            SettingsSection::ALL
                .into_iter()
                .filter(move |s| s.group() == group)
                .map(move |s| {
                    when(
                        move || matches.with(|m| m.contains(&s)),
                        move || {
                            ui::controls::clickable_row(
                                s.test_id(),
                                move || section.get() == s,
                                move || store.set_settings_section(s),
                                view().px_2().py_1p5().child(
                                    text(s.label()).text_sm().text_color(ui::fg).style_when(
                                        move || section.get() == s,
                                        |st| st.font_weight(FontWeight::MEDIUM),
                                    ),
                                ),
                            )
                        },
                    )
                }),
        )
}

/// A pressable row with a hint (the rail's back button).
fn button_row<P: Fn() + 'static, C: IntoElement>(
    test_id: &str,
    hint: &'static str,
    on_press: P,
    content: C,
) -> impl IntoElement + use<P, C> {
    ui::controls::hinted_row(test_id, hint, on_press, content)
}

// ---------------------------------------------------------------- Header

fn settings_header(store: AppStore, section: Memo<SettingsSection>) -> impl IntoElement {
    let changed = computed(move || store.read(|app| app.preferences.changed_count()));
    let confirm_reset = signal(false);
    view().w_full().items_center().px_8().pt_6().pb_4().child(
        view()
            .w_full()
            .max_w(px(CONTENT_MAX_WIDTH))
            .flex_row()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap_1()
                    .child(
                        view().test_id("settings-title").child(
                            text(move || SharedString::from(section.get().label()))
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                        ),
                    )
                    .child(
                        view().test_id("settings-subtitle").child(
                            text(move || SharedString::from(section.get().subtitle()))
                                .text_sm()
                                .number_of_lines(1)
                                .text_color(ui::muted_fg),
                        ),
                    ),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child(when(
                        move || changed.get() > 0,
                        move || {
                            view().test_id("settings-reset-count").child(pill_badge(
                                move || SharedString::from(format!("已改 {} 项", changed.get())),
                                false,
                            ))
                        },
                    ))
                    .child(when(
                        move || !confirm_reset.get() || changed.get() == 0,
                        move || {
                            action_button(
                                "settings-reset-btn",
                                "恢复默认设置",
                                false,
                                move || changed.get() == 0,
                                move || confirm_reset.set(true),
                            )
                        },
                    ))
                    .child(when(
                        move || confirm_reset.get() && changed.get() > 0,
                        move || {
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1p5()
                                .child(quiet_button(
                                    "settings-reset-cancel-btn",
                                    "取消",
                                    || false,
                                    || false,
                                    move || confirm_reset.set(false),
                                ))
                                .child(action_button(
                                    "settings-reset-confirm-btn",
                                    "确认恢复",
                                    true,
                                    || false,
                                    move || {
                                        confirm_reset.set(false);
                                        store.restore_default_preferences();
                                    },
                                ))
                        },
                    )),
            ),
    )
}

// ---------------------------------------------------------------- Body

fn settings_body(store: AppStore, section: Memo<SettingsSection>) -> impl IntoElement {
    // Seat, pairing and skills reuse their own scrolling panels; the rest share one scroll.
    let is_panel = move || {
        matches!(
            section.get(),
            SettingsSection::Seat | SettingsSection::Pairing | SettingsSection::Skills
        )
    };
    let is = move |s: SettingsSection| move || section.get() == s;
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(when(is(SettingsSection::Seat), move || {
            seat_panel(store, true)
        }))
        .child(when(is(SettingsSection::Pairing), move || {
            pairing_panel(store, true)
        }))
        .child(when(is(SettingsSection::Skills), move || {
            skills_panel_with_footer(
                store,
                Some(view().pt_3().pb_4().child(browser_mcp_group(store)).into_element()),
            )
        }))
        .child(when(
            move || !is_panel(),
            move || {
                scroll().test_id("settings-scroll").flex_1().child(
                    view().w_full().items_center().px_8().pb(px(40.0)).child(
                        view()
                            .w_full()
                            .max_w(px(CONTENT_MAX_WIDTH))
                            .gap_6()
                            .child(when(is(SettingsSection::General), move || {
                                general_section(store)
                            }))
                            .child(when(is(SettingsSection::Appearance), move || {
                                appearance_section(store)
                            }))
                            .child(when(is(SettingsSection::Chat), move || chat_section(store)))
                            .child(when(is(SettingsSection::Keybindings), keybindings_section))
                            .child(when(is(SettingsSection::Rules), move || {
                                rules_section(store)
                            }))
                            .child(when(is(SettingsSection::Jobs), move || jobs_section(store)))
                            .child(when(is(SettingsSection::Sources), move || {
                                sources_section(store)
                            }))
                            .child(when(is(SettingsSection::Feishu), move || {
                                feishu_section(store)
                            }))
                            .child(when(is(SettingsSection::Archived), move || {
                                archived_section(store)
                            }))
                            .child(when(is(SettingsSection::Diagnostics), move || {
                                diagnostics_section(store)
                            })),
                    ),
                )
            },
        ))
}

// ---------------------------------------------------------------- 通用

fn format_utc_offset(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let abs = minutes.abs();
    if abs % 60 == 0 {
        format!("UTC{sign}{}", abs / 60)
    } else {
        format!("UTC{sign}{}:{:02}", abs / 60, abs % 60)
    }
}

fn timezone_label(offset: Option<i32>) -> String {
    TIMEZONE_CHOICES
        .iter()
        .find(|(m, _)| *m == offset)
        .map_or_else(
            || offset.map_or_else(|| TIMEZONE_CHOICES[0].1.to_owned(), format_utc_offset),
            |(_, label)| (*label).to_owned(),
        )
}

fn general_section(store: AppStore) -> impl IntoElement {
    view()
        .gap_6()
        .child(settings_group(
            "settings-group-startup",
            "启动与通知",
            vec![
                settings_row(
                    "settings-row-restore-route",
                    "启动时恢复上次打开的项目或线程",
                    "重新打开应用后，自动回到上次停留的项目或线程",
                    toggle_switch(
                        "settings-restore-route-toggle",
                        "启动时恢复上次打开的项目或线程",
                        move || store.read(|app| app.preferences.restore_last_route),
                        move |on| store.set_restore_last_route(on),
                    ),
                ),
                settings_row(
                    "settings-row-notification",
                    "桌面通知",
                    "线程完成、出错或等你审批时怎样提醒",
                    segmented_control(
                        "settings-notification",
                        NotificationMode::ALL
                            .iter()
                            .map(|m| (m.id(), m.label()))
                            .collect(),
                        move || store.read(|app| app.preferences.notification_mode.id()),
                        move |id| {
                            if let Some(m) =
                                NotificationMode::ALL.into_iter().find(|m| m.id() == id)
                            {
                                store.set_notification_mode(m);
                            }
                        },
                    ),
                ),
            ],
        ))
        .child(settings_group(
            "settings-group-time",
            "时间",
            vec![settings_row(
                "settings-row-timezone",
                "时间线日历时区",
                "今日与项目时间线按这个时区分天、显示时刻",
                menu_select(
                    "settings-timezone-select",
                    "时间线日历时区",
                    move || {
                        SharedString::from(timezone_label(
                            store.read(|app| app.preferences.timeline_utc_offset_minutes),
                        ))
                    },
                    200.0,
                    move || {
                        let current = store.read(|app| app.preferences.timeline_utc_offset_minutes);
                        let mut opts: Vec<MenuOption> = TIMEZONE_CHOICES
                            .iter()
                            .map(|(m, label)| {
                                MenuOption::new(
                                    m.map_or_else(
                                        || TIMEZONE_DEFAULT_VALUE.to_owned(),
                                        |v| v.to_string(),
                                    ),
                                    *label,
                                )
                            })
                            .collect();
                        if let Some(m) = current
                            && !TIMEZONE_CHOICES.iter().any(|(c, _)| *c == Some(m))
                        {
                            opts.push(MenuOption::new(m.to_string(), format_utc_offset(m)));
                        }
                        opts
                    },
                    move || {
                        Some(store.read(|app| {
                            app.preferences.timeline_utc_offset_minutes.map_or_else(
                                || TIMEZONE_DEFAULT_VALUE.to_owned(),
                                |m| m.to_string(),
                            )
                        }))
                    },
                    || false,
                    move |v: &str| {
                        let offset = if v == TIMEZONE_DEFAULT_VALUE {
                            None
                        } else {
                            v.parse::<i32>().ok()
                        };
                        store.set_timeline_utc_offset_preference(offset);
                    },
                ),
            )],
        ))
        .child(hub_runtime_group(store))
        .child(soul_groups(store))
}

// ---------------------------------------------------------------- 通用 · 工作方式与偏好（魂层）

fn learned_kind_label(kind: LearnedKindView) -> &'static str {
    match kind {
        LearnedKindView::StyleNote => "风格要点",
        LearnedKindView::FewShotExample => "定稿示例",
        LearnedKindView::Memory => "记忆",
        LearnedKindView::Insight => "洞察",
        LearnedKindView::ReminderPref => "提醒偏好",
        LearnedKindView::Other => "其他",
    }
}

fn learning_domain_label(domain: LearningDomainView) -> &'static str {
    match domain {
        LearningDomainView::Work => "工作",
        LearningDomainView::Personal => "私人",
    }
}

/// Where a learned item came from, in words; internal ids never reach the screen.
fn learned_provenance(item: &LearnedItemView) -> String {
    let p = item.provenance.trim();
    let source = if p.starts_with("ob_") {
        "来自外发定稿".to_owned()
    } else if p.is_empty() || p.starts_with("lane_") || p.starts_with("th_") {
        "来自对话".to_owned()
    } else {
        redact_ids(p)
    };
    match item.recipient_key.as_deref().map(str::trim) {
        Some(r) if !r.is_empty() => format!("{source} · 对 {}", redact_ids(r)),
        _ => source,
    }
}

fn water_level_of(app: &ut_client::app_state::DesktopAppState) -> Option<WaterLevelView> {
    app.soul_status
        .as_ref()
        .map(|s| s.water_level.clone())
        .or_else(|| app.today_briefing.as_ref().and_then(|b| b.water_level.clone()))
}

fn water_level_label(level: Option<&WaterLevelView>) -> String {
    match level {
        Some(l) if l.mode == WaterLevelMode::Rest => {
            format!("省心中 · 第 {} 天", l.days_in_rest.max(1))
        }
        Some(_) => "常态".to_owned(),
        None => "未读取".to_owned(),
    }
}

fn dream_files_line(run: &DreamRunView) -> String {
    run.files
        .iter()
        .map(|f| format!("{} +{} / -{}", f.path, f.added_count, f.removed_count))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Water level, learned style and nightly memory: one scroll with the rest of 通用.
fn soul_groups(store: AppStore) -> impl IntoElement {
    view()
        .test_id("settings-soul")
        .gap_6()
        .child(water_level_group(store))
        .child(rule_candidates_group(store))
        .child(learned_group(store))
        .child(dream_group(store))
}

fn water_level_group(store: AppStore) -> impl IntoElement {
    let level = computed(move || store.read(water_level_of));
    let is_rest = move || level.with(|l| l.as_ref().is_some_and(|l| l.mode == WaterLevelMode::Rest));
    settings_group(
        "settings-water-level-section",
        "水位与提醒节奏",
        vec![
            settings_row(
                "settings-row-water-level",
                move || level.with(|l| SharedString::from(water_level_label(l.as_ref()))),
                "省心时只推待回复与告警，其余攒到次日晨报",
                action_button(
                    "settings-water-level-toggle",
                    move || SharedString::from(if is_rest() { "恢复常态" } else { "切至省心" }),
                    false,
                    move || level.with(Option::is_none) || store.read(|app| app.is_unpaired()),
                    move || store.set_water_level(!is_rest()),
                ),
            ),
            settings_row(
                "settings-row-proactive-cap",
                "今日主动提醒",
                move || {
                    store.read(|app| {
                        SharedString::from(app.soul_status.as_ref().map_or_else(
                            || "连接主端后显示今天已推送的条数".to_owned(),
                            |s| {
                                format!(
                                    "今天已主动推送 {} 条，上限 {} 条；攒到明早 {} 条",
                                    s.proactive_sent_today, s.daily_cap, s.buffered_morning_count
                                )
                            },
                        ))
                    })
                },
                view().test_id("settings-proactive-cap").child(pill_badge(
                    move || {
                        store.read(|app| {
                            SharedString::from(app.soul_status.as_ref().map_or_else(
                                || "—".to_owned(),
                                |s| format!("{} / {}", s.proactive_sent_today, s.daily_cap),
                            ))
                        })
                    },
                    false,
                )),
            ),
        ],
    )
}

fn rule_candidate_row(store: AppStore, item: ReadSignal<RuleCandidateView>) -> impl IntoElement {
    let id = item.with_untracked(|i| i.id.clone());
    let slug = sanitize_id(&id);
    let rewrite = signal(String::new());
    let source_lines = computed(move || {
        let offset = store.read(|app| app.timeline_utc_offset_minutes);
        let today = store.read(|app| app.timeline_today());
        item.with(|i| {
            i.sources
                .iter()
                .map(|source| {
                    let lane = store
                        .read(|app| {
                            app.session
                                .store
                                .threads
                                .get(&LaneId::from(source.lane.as_str()))
                                .and_then(|t| t.title.as_deref())
                                .map(str::to_owned)
                        })
                        .unwrap_or_else(|| source.lane.clone());
                    format!(
                        "{} · {}",
                        redact_ids(&lane),
                        format_when(source.ts_ms, offset, today)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
    });
    let button_id = move |action: &str| {
        item.with_untracked(|i| format!("settings-rule-{action}-{}", sanitize_id(&i.id)))
    };
    let decide = move |decision| {
        store.decide_rule_candidate(item.with_untracked(|i| i.id.clone()), decision)
    };
    let busy = move || store.read(|app| app.rule_review_busy());
    let accepted = move || item.with(|i| i.accepted);
    view()
        .test_id(&format!("settings-rule-candidate-{slug}"))
        .gap_2()
        .px_4()
        .py_3()
        .border_t_1()
        .border_color(ui::border_color)
        .child(
            text(move || item.with(|i| SharedString::from(i.text.clone())))
                .text_sm()
                .text_color(ui::fg),
        )
        .child(
            text(move || SharedString::from(source_lines.get()))
                .text_xs()
                .text_color(ui::muted_fg),
        )
        .child(when(accepted, move || {
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(pill_badge("已收下", false))
                .child(quiet_button(
                    &button_id("undo"),
                    "撤销收下",
                    || false,
                    busy,
                    move || decide(RuleDecision::Undo),
                ))
        }))
        .child(when(
            move || !accepted(),
            move || {
                let editing = signal(false);
                let submit = move || {
                    let text = rewrite.get_untracked().trim().to_owned();
                    if !text.is_empty() {
                        decide(RuleDecision::Rewrite { text });
                    }
                };
                view()
                    .gap_2()
                    .child(when(
                        move || !editing.get(),
                        move || {
                            view()
                                .flex_row()
                                .flex_wrap()
                                .gap_2()
                                .child(action_button(
                                    &button_id("accept"),
                                    "收下",
                                    false,
                                    busy,
                                    move || decide(RuleDecision::Accept),
                                ))
                                .child(quiet_button(
                                    &button_id("edit"),
                                    "改写",
                                    || false,
                                    busy,
                                    move || {
                                        rewrite.set(item.with_untracked(|i| i.text.clone()));
                                        editing.set(true);
                                    },
                                ))
                                .child(quiet_button(
                                    &button_id("reject"),
                                    "不要",
                                    || false,
                                    busy,
                                    move || decide(RuleDecision::Reject),
                                ))
                        },
                    ))
                    .child(when(
                        move || editing.get(),
                        move || {
                            view()
                                .flex_row()
                                .gap_2()
                                .child(ime_input_field(
                                    &button_id("rewrite"),
                                    "写下希望保留的规则",
                                    busy,
                                    move || rewrite.get(),
                                    move |v| rewrite.set(v.to_owned()),
                                    move |_| submit(),
                                ))
                                .child(action_button(
                                    &button_id("rewrite-submit"),
                                    "改写并收下",
                                    false,
                                    move || busy() || rewrite.get().trim().is_empty(),
                                    submit,
                                ))
                                .child(quiet_button(
                                    &format!("{}-cancel", button_id("rewrite")),
                                    "取消",
                                    || false,
                                    busy,
                                    move || editing.set(false),
                                ))
                        },
                    ))
            },
        ))
}

fn rule_candidates_group(store: AppStore) -> impl IntoElement {
    let items = computed(move || store.read(|app| app.rule_candidates.clone()));
    let pending = computed(move || items.with(|xs| xs.iter().filter(|i| !i.accepted).count()));
    view()
        .test_id("settings-rule-candidates-section")
        .w_full()
        .gap_2()
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    text("每日复盘 · 规则候选")
                        .px_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::muted_fg),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(when(
                            move || pending.get() > 0,
                            move || {
                                pill_badge(
                                    move || SharedString::from(format!("待审 {}", pending.get())),
                                    true,
                                )
                            },
                        ))
                        .child(quiet_button(
                            "settings-rule-candidates-refresh",
                            "刷新",
                            || false,
                            move || store.read(|app| app.rule_review_busy()),
                            move || store.refresh_rule_candidates(),
                        )),
                ),
        )
        .child(when(
            move || pending.get() > 0,
            move || {
                text("以下初稿整理自你在对话中的纠正。今后遇到类似情况，你希望我怎么做？可以跳过。")
                    .test_id("settings-rule-candidates-question")
                    .text_xs()
                    .text_color(ui::muted_fg)
            },
        ))
        .child(when(
            move || items.with(Vec::is_empty),
            move || {
                text(move || {
                    store.read(|app| {
                        SharedString::from(if app.rule_candidates_loading {
                            "正在读取规则…"
                        } else if !app.session.connection.state().is_connected() {
                            "连接主端后可查看。"
                        } else {
                            "暂无规则候选。"
                        })
                    })
                })
                .test_id("settings-rule-candidates-empty")
                .px_4()
                .py_3()
                .rounded(px(12.0))
                .border_1()
                .border_color(ui::border_color)
                .text_xs()
                .text_color(ui::muted_fg)
            },
        ))
        .child(when(
            move || items.with(|xs| !xs.is_empty()),
            move || {
                list_card(
                    "settings-rule-candidates-list",
                    each(
                        items,
                        |i: &RuleCandidateView| i.id.clone(),
                        move |item, _| rule_candidate_row(store, item),
                    ),
                )
            },
        ))
}

fn learned_group(store: AppStore) -> impl IntoElement {
    let domain = signal(None::<LearningDomainView>);
    let items = computed(move || {
        let d = domain.get();
        store.read(|app| {
            app.learned_items
                .iter()
                .filter(|i| i.status == LearnedStatusView::Active)
                .filter(|i| d.is_none_or(|d| i.domain == d))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let pick = move |d: Option<LearningDomainView>| {
        domain.set(d);
        store.refresh_learned_items(d, false);
    };
    view()
        .test_id("settings-learned-section")
        .w_full()
        .gap_2()
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    text("学到的（风格与记忆）")
                        .px_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::muted_fg),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(filter_pill(
                            "settings-learned-filter-all",
                            "全部",
                            move || domain.get().is_none(),
                            move || pick(None),
                        ))
                        .child(filter_pill(
                            "settings-learned-filter-work",
                            "工作",
                            move || domain.get() == Some(LearningDomainView::Work),
                            move || pick(Some(LearningDomainView::Work)),
                        ))
                        .child(filter_pill(
                            "settings-learned-filter-personal",
                            "私人",
                            move || domain.get() == Some(LearningDomainView::Personal),
                            move || pick(Some(LearningDomainView::Personal)),
                        ))
                        .child(quiet_button(
                            "settings-soul-refresh",
                            "刷新",
                            || false,
                            move || store.read(|app| app.is_unpaired()),
                            move || store.refresh_soul_panel(domain.get_untracked()),
                        )),
                ),
        )
        .child(when(
            move || items.with(Vec::is_empty),
            move || {
                text(move || {
                    store.read(|app| {
                        SharedString::from(if app.learned_loading {
                            "正在读取学到的条目…"
                        } else {
                            "还没有学到的条目。你改定外发稿后，这里会记下可复用的写法，随时可否决。"
                        })
                    })
                })
                .test_id("settings-learned-empty")
                .px_4()
                .py_3()
                .rounded(px(12.0))
                .border_1()
                .border_color(ui::border_color)
                .text_xs()
                .text_color(ui::muted_fg)
            },
        ))
        .child(when(
            move || items.with(|l| !l.is_empty()),
            move || {
                list_card(
                    "settings-learned-list",
                    each(
                        items,
                        |i: &LearnedItemView| i.id.clone(),
                        move |item, _| learned_row(store, item),
                    ),
                )
            },
        ))
}

fn learned_row(store: AppStore, item: ReadSignal<LearnedItemView>) -> impl IntoElement {
    // Rows are keyed by id, which never changes for the row.
    let id = item.with_untracked(|i| i.id.clone());
    let slug = sanitize_id(&id);
    view()
        .test_id(&format!("settings-learned-{slug}"))
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .border_t_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_1()
                .child(
                    text(move || item.with(|i| SharedString::from(i.summary.clone())))
                        .text_sm()
                        .number_of_lines(2)
                        .text_color(ui::fg),
                )
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(pill_badge(
                            move || item.with(|i| SharedString::from(learned_kind_label(i.kind))),
                            false,
                        ))
                        .child(pill_badge(
                            move || {
                                item.with(|i| SharedString::from(learning_domain_label(i.domain)))
                            },
                            false,
                        ))
                        .child(eyebrow_text(move || {
                            item.with(|i| SharedString::from(learned_provenance(i)))
                        })),
                ),
        )
        .child(quiet_button(
            &format!("settings-learned-veto-{slug}"),
            "否决",
            || false,
            move || store.read(|app| app.is_unpaired()),
            move || store.veto_learned_item(id.clone(), None),
        ))
}

fn dream_group(store: AppStore) -> impl IntoElement {
    let runs = computed(move || store.read(|app| app.dream_history.clone()));
    view()
        .test_id("settings-dream-section")
        .w_full()
        .gap_2()
        .child(
            text("夜间记忆沉淀与遗忘")
                .px_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::muted_fg),
        )
        .child(when(
            move || runs.with(Vec::is_empty),
            move || {
                text(move || {
                    store.read(|app| {
                        SharedString::from(if app.dream_loading {
                            "正在读取夜间沉淀记录…"
                        } else {
                            "还没有夜间记忆沉淀记录。"
                        })
                    })
                })
                .test_id("settings-dream-empty")
                .px_4()
                .py_3()
                .rounded(px(12.0))
                .border_1()
                .border_color(ui::border_color)
                .text_xs()
                .text_color(ui::muted_fg)
            },
        ))
        .child(when(
            move || runs.with(|r| !r.is_empty()),
            move || {
                list_card(
                    "settings-dream-list",
                    each(
                        runs,
                        |r: &DreamRunView| r.run_id.clone(),
                        move |run, _| dream_row(store, run),
                    ),
                )
            },
        ))
        .child(forget_form(store))
}

fn dream_row(store: AppStore, run: ReadSignal<DreamRunView>) -> impl IntoElement {
    // Rows are keyed by run id, which never changes for the row.
    let run_id = run.with_untracked(|r| r.run_id.clone());
    let slug = sanitize_id(&run_id);
    let rolled_back = move || run.with(|r| r.rolled_back_at.is_some());
    view()
        .test_id(&format!("settings-dream-{slug}"))
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .border_t_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_1()
                .child(
                    text(move || run.with(|r| SharedString::from(r.summary_line.clone())))
                        .text_sm()
                        .number_of_lines(2)
                        .text_color(ui::fg),
                )
                .child(eyebrow_text(move || {
                    store.read(|app| {
                        run.with(|r| {
                            let when = format_when(
                                r.ts_ms,
                                app.timeline_utc_offset_minutes,
                                app.timeline_today(),
                            );
                            let files = dream_files_line(r);
                            SharedString::from(if files.is_empty() {
                                when
                            } else {
                                format!("{when} · {files}")
                            })
                        })
                    })
                })),
        )
        .child(when(rolled_back, move || {
            view()
                .test_id(&format!("settings-dream-rolled-{slug}"))
                .child(pill_badge("已回滚", false))
        }))
        .child(when(
            move || !rolled_back(),
            move || {
                let run_id = run_id.clone();
                quiet_button(
                    &format!("settings-dream-rollback-{}", sanitize_id(&run_id)),
                    "撤销此次变动",
                    || false,
                    move || store.read(|app| app.is_unpaired()),
                    move || store.rollback_dream_run(run_id.clone()),
                )
            },
        ))
}

/// `显式遗忘条目`: the fields clear on submit so memory text never lingers in form state.
fn forget_form(store: AppStore) -> impl IntoElement {
    let path = signal(String::new());
    let line = signal(String::new());
    let reason = signal(String::new());
    let blocked = move || {
        path.with(|p| p.trim().is_empty())
            || line.with(|l| l.trim().is_empty())
            || store.read(|app| app.is_unpaired())
    };
    let submit = move || {
        let p = path.get_untracked().trim().to_owned();
        let l = line.get_untracked().trim().to_owned();
        if p.is_empty() || l.is_empty() {
            return;
        }
        let r = reason.get_untracked().trim().to_owned();
        let r = if r.is_empty() { "主动遗忘".to_owned() } else { r };
        path.set(String::new());
        line.set(String::new());
        reason.set(String::new());
        store.forget_memory_entry(p, l, r);
    };
    view()
        .test_id("settings-forget-form")
        .w_full()
        .gap_2()
        .p_4()
        .rounded(px(12.0))
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        .child(
            text("显式遗忘条目")
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ui::fg),
        )
        .child(
            text("写下文件和那一行原文，主端会把它从记忆里移除，原文归档备查。")
                .text_xs()
                .text_color(ui::muted_fg),
        )
        .child(
            view()
                .flex_row()
                .gap_2()
                .child(inline_input(
                    180.0,
                    ime_input_field(
                        "settings-forget-path",
                        "文件，如 USER.md",
                        || false,
                        move || path.get(),
                        move |v| path.set(v.to_owned()),
                        move |_| submit(),
                    ),
                ))
                .child(view().flex_1().min_w(px(0.0)).child(ime_input_field(
                    "settings-forget-line",
                    "要遗忘的那一行原文",
                    || false,
                    move || line.get(),
                    move |v| line.set(v.to_owned()),
                    move |_| submit(),
                ))),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(view().flex_1().min_w(px(0.0)).child(ime_input_field(
                    "settings-forget-reason",
                    "原因（可留空）",
                    || false,
                    move || reason.get(),
                    move |v| reason.set(v.to_owned()),
                    move |_| submit(),
                )))
                .child(action_button(
                    "settings-forget-submit",
                    "遗忘这一条",
                    false,
                    blocked,
                    submit,
                )),
        )
}

/// IANA presets for the hub's scheduling time zone (`hub.yaml` `tz`).
const HUB_TZ_PRESETS: [(&str, &str); 6] = [
    ("Asia/Shanghai", "上海 · Asia/Shanghai"),
    ("Asia/Tokyo", "东京 · Asia/Tokyo"),
    ("America/Los_Angeles", "洛杉矶 · America/Los_Angeles"),
    ("America/New_York", "纽约 · America/New_York"),
    ("Europe/London", "伦敦 · Europe/London"),
    ("UTC", "协调世界时 · UTC"),
];

fn hub_tz_label(tz: &str) -> String {
    HUB_TZ_PRESETS
        .iter()
        .find(|(id, _)| *id == tz)
        .map_or_else(|| tz.to_owned(), |(_, label)| (*label).to_owned())
}

/// 主端运行与调度: the hub's own time zone, separate from this device's display zone above.
fn hub_runtime_group(store: AppStore) -> impl IntoElement {
    view()
        .gap_2()
        .child(settings_group(
            "settings-group-hub-runtime",
            "主端运行与调度",
            vec![settings_row(
                "settings-row-hub-tz",
                "主端 IANA 时区",
                "定时任务、早报与语义分拣按这个时区计算；与上面的本机显示时区互不影响",
                menu_select(
                    "settings-hub-tz-select",
                    "主端 IANA 时区",
                    move || {
                        SharedString::from(
                            hub_read(store, |h| hub_tz_label(&h.tz))
                                .unwrap_or_else(|| "未连接主端".to_owned()),
                        )
                    },
                    220.0,
                    move || {
                        let current = hub_read(store, |h| h.tz.clone()).unwrap_or_default();
                        let mut opts: Vec<MenuOption> = HUB_TZ_PRESETS
                            .iter()
                            .map(|(id, label)| MenuOption::new(*id, *label))
                            .collect();
                        if !current.is_empty() && !HUB_TZ_PRESETS.iter().any(|(id, _)| *id == current)
                        {
                            opts.push(MenuOption::new(current.clone(), current));
                        }
                        opts
                    },
                    move || hub_read(store, |h| h.tz.clone()),
                    move || {
                        store.read(|app| {
                            app.hub_settings.is_none() || app.hub_settings_saving || app.is_unpaired()
                        })
                    },
                    move |v: &str| {
                        if hub_read(store, |h| h.tz != v).unwrap_or(false) {
                            save_hub(
                                store,
                                HubSettingsPatch {
                                    tz: Some(v.to_owned()),
                                    ..HubSettingsPatch::default()
                                },
                            );
                        }
                    },
                ),
            )],
        ))
        .child(when(
            move || hub_read(store, |h| h.tz_overridden_by_env).unwrap_or(false),
            || {
                calm_banner(
                    "settings-hub-tz-env-override",
                    "主端宿主机设置了 UT_TZ 环境变量，它会覆盖 hub.yaml 里的时区：这里的改动会保存，但要等去掉该变量并重启主端后才生效。",
                )
            },
        ))
        .child(hub_settings_notices(store))
}

// ---------------------------------------------------------------- 外观

fn appearance_section(store: AppStore) -> impl IntoElement {
    let scale = computed(move || store.read(|app| app.preferences.font_scale));
    view()
        .gap_6()
        .child(settings_group(
            "settings-group-appearance",
            "主题与排版",
            vec![
                settings_row(
                    "settings-row-theme",
                    "主题模式",
                    "跟随系统，或固定浅色 / 深色，切换即时生效",
                    segmented_control(
                        "settings-theme",
                        ThemeMode::ALL.iter().map(|m| (m.id(), m.label())).collect(),
                        move || store.read(|app| app.preferences.theme_mode.id()),
                        move |id| {
                            if let Some(m) = ThemeMode::ALL.into_iter().find(|m| m.id() == id) {
                                store.set_theme_mode(m);
                            }
                        },
                    ),
                ),
                settings_row(
                    "settings-row-font-scale",
                    "排版与文字密度",
                    "紧凑适合小屏，宽松适合长时间阅读",
                    segmented_control(
                        "settings-font-scale",
                        FontScale::ALL.iter().map(|m| (m.id(), m.label())).collect(),
                        move || store.read(|app| app.preferences.font_scale.id()),
                        move |id| {
                            if let Some(m) = FontScale::ALL.into_iter().find(|m| m.id() == id) {
                                store.set_font_scale(m);
                            }
                        },
                    ),
                ),
            ],
        ))
        .child(
            view()
                .gap_2()
                .child(
                    text("预览")
                        .px_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::muted_fg),
                )
                .child(
                    view()
                        .test_id("settings-appearance-preview")
                        .flex_row()
                        .gap_3()
                        .child(preview_swatch("纸面", ui::sidebar_bg, ui::fg))
                        .child(preview_swatch("活页", ui::surface_bg, ui::fg))
                        .child(preview_swatch("墨色", ui::primary_bg, ui::primary_fg))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .p(move || px(12.0 * scale.get().factor()))
                                .gap(move || px(4.0 * scale.get().factor()))
                                .rounded(px(12.0))
                                .border_1()
                                .border_color(ui::border_color)
                                .bg(ui::card_bg)
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_1p5()
                                        .child(status_dot(ui::status_pending_color))
                                        .child(
                                            text("今日 · 3 件事等你定夺")
                                                .text_size(move || px(14.0 * scale.get().factor()))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ui::fg),
                                        ),
                                )
                                .child(
                                    text("夜班排班草稿已更新，等你确认后外发")
                                        .text_size(move || px(12.0 * scale.get().factor()))
                                        .number_of_lines(1)
                                        .text_color(ui::muted_fg),
                                ),
                        ),
                ),
        )
}

fn preview_swatch(
    label: &'static str,
    bg: fn() -> AdaptiveColor,
    ink: fn() -> AdaptiveColor,
) -> impl IntoElement {
    view()
        .w(px(72.0))
        .h(px(64.0))
        .p_2()
        .justify_end()
        .rounded(px(10.0))
        .border_1()
        .border_color(ui::border_color)
        .bg(bg)
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink),
        )
}

// ---------------------------------------------------------------- 对话与输入

/// Default-agent picker rows: follow the role, each agent's default model, then its models.
fn agent_options(catalog: &[AgentModelGroup], current: Option<&str>) -> Vec<MenuOption> {
    let mut options = vec![MenuOption::new(AGENT_PRESET_DEFAULT, "默认（跟随角色）").group("角色")];
    for g in catalog {
        options.push(
            MenuOption::new(g.agent.0.clone(), format!("{} · 默认模型", g.agent.0))
                .group(g.label.clone()),
        );
        for m in &g.models {
            options.push(MenuOption::new(m.value(), m.label.clone()).group(g.label.clone()));
        }
    }
    if let Some(c) = current
        && !options.iter().any(|o| o.value == c)
    {
        options.push(MenuOption::new(c, c).group("当前"));
    }
    options
}

fn agent_label(catalog: &[AgentModelGroup], current: Option<&str>) -> String {
    let Some(spec) = current.and_then(agent_spec_from_value) else {
        return "默认（跟随角色）".to_owned();
    };
    match spec.model.as_deref() {
        Some(model) => catalog
            .iter()
            .find(|g| g.agent == spec.agent)
            .and_then(|g| g.models.iter().find(|m| m.model == model))
            .map_or_else(
                || format!("{} · {model}", spec.agent.0),
                |m| m.label.clone(),
            ),
        None => format!("{} · 默认模型", spec.agent.0),
    }
}

fn chat_section(store: AppStore) -> impl IntoElement {
    view()
        .gap_6()
        .child(settings_group(
            "settings-group-defaults",
            "新线程默认值",
            vec![
                settings_row(
                    "settings-row-default-agent",
                    "默认智能体 / 模型",
                    "新开线程时预选；也可以在输入框底栏随时改",
                    menu_select(
                        "settings-default-agent-select",
                        "默认智能体与模型",
                        move || {
                            store.read(|app| {
                                SharedString::from(agent_label(
                                    &app.model_catalog(),
                                    app.preferences.default_agent.as_deref(),
                                ))
                            })
                        },
                        220.0,
                        move || {
                            store.read(|app| {
                                agent_options(
                                    &app.model_catalog(),
                                    app.preferences.default_agent.as_deref(),
                                )
                            })
                        },
                        move || {
                            Some(store.read(|app| {
                                app.preferences
                                    .default_agent
                                    .clone()
                                    .unwrap_or_else(|| AGENT_PRESET_DEFAULT.to_owned())
                            }))
                        },
                        || false,
                        move |v: &str| store.set_default_agent_preference(Some(v.to_owned())),
                    ),
                ),
                settings_row(
                    "settings-row-default-thinking",
                    "默认思考深度",
                    "越深越慢，适合复杂排查；默认交给模型自己决定",
                    menu_select(
                        "settings-default-thinking-select",
                        "默认思考深度",
                        move || {
                            store.read(|app| {
                                SharedString::from(format!(
                                    "思考 · {}",
                                    thinking_label(
                                        app.preferences
                                            .default_thinking
                                            .as_deref()
                                            .unwrap_or(THINKING_DEFAULT)
                                    )
                                ))
                            })
                        },
                        160.0,
                        move || {
                            store.read(|app| {
                                let spec = app
                                    .preferences
                                    .default_agent
                                    .as_deref()
                                    .and_then(agent_spec_from_value);
                                let levels =
                                    thinking_levels_for(&app.model_catalog(), spec.as_ref());
                                let mut opts =
                                    vec![MenuOption::new(THINKING_DEFAULT, "思考 · 默认")];
                                for l in levels {
                                    if !l.eq_ignore_ascii_case(THINKING_DEFAULT) {
                                        let title = format!("思考 · {}", thinking_label(&l));
                                        opts.push(MenuOption::new(l, title));
                                    }
                                }
                                if let Some(c) = app.preferences.default_thinking.as_deref()
                                    && !opts.iter().any(|o| o.value == c)
                                {
                                    opts.push(MenuOption::new(
                                        c,
                                        format!("思考 · {}", thinking_label(c)),
                                    ));
                                }
                                opts
                            })
                        },
                        move || {
                            Some(store.read(|app| {
                                app.preferences
                                    .default_thinking
                                    .clone()
                                    .unwrap_or_else(|| THINKING_DEFAULT.to_owned())
                            }))
                        },
                        || false,
                        move |v: &str| store.set_default_thinking_preference(Some(v.to_owned())),
                    ),
                ),
            ],
        ))
        .child(settings_group(
            "settings-group-composer",
            "输入与活页",
            vec![
                settings_row(
                    "settings-row-send-shortcut",
                    "发送消息快捷键",
                    move || {
                        SharedString::from(store.read(|app| app.preferences.send_shortcut.hint()))
                    },
                    segmented_control(
                        "settings-send-shortcut",
                        SendShortcut::ALL
                            .iter()
                            .map(|m| (m.id(), m.label()))
                            .collect(),
                        move || store.read(|app| app.preferences.send_shortcut.id()),
                        move |id| {
                            if let Some(m) = SendShortcut::ALL.into_iter().find(|m| m.id() == id) {
                                store.set_send_shortcut(m);
                            }
                        },
                    ),
                ),
                settings_row(
                    "settings-row-auto-inspector",
                    "点击证据或发件箱时自动展开右侧活页",
                    "关闭后只在你按 ⌘\\ 或点「活页」时打开",
                    toggle_switch(
                        "settings-auto-inspector-toggle",
                        "点击证据或发件箱时自动展开右侧活页",
                        move || store.read(|app| app.preferences.auto_open_inspector),
                        move |on| store.set_auto_open_inspector(on),
                    ),
                ),
                settings_row(
                    "settings-row-code-files",
                    "产物与文件区默认显示代码文件",
                    "默认只列文档、表格与网页产物；打开后源码文件也一并列出",
                    toggle_switch(
                        "settings-code-files-toggle",
                        "产物与文件区默认显示代码文件",
                        move || store.read(|app| app.preferences.show_code_files_default),
                        move |on| store.set_show_code_files_default(on),
                    ),
                ),
            ],
        ))
}

// ---------------------------------------------------------------- 快捷键

fn keybindings_section() -> impl IntoElement {
    let mac = matches!(os(), Os::MacOs | Os::Ios);
    view()
        .test_id("settings-keybindings")
        .gap_6()
        .children(SHORTCUT_CATEGORIES.into_iter().map(move |cat| {
            let rows = DESKTOP_SHORTCUTS
                .iter()
                .enumerate()
                .filter(|(_, s)| s.category == cat)
                .map(|(idx, s)| {
                    settings_row(
                        &format!("settings-shortcut-{idx}"),
                        s.action,
                        s.note,
                        kbd_badge(if mac { s.keys_mac } else { s.keys_other }),
                    )
                })
                .collect();
            settings_group(&format!("settings-shortcuts-{cat}"), cat, rows)
        }))
}

// ---------------------------------------------------------------- 角色与规则

/// A card whose rows (added with `border_t_1`) come from a reactive list; the inner `-1` offset
/// tucks the first row's top hairline under the card edge.
fn list_card<R: IntoElement>(test_id: &str, rows: R) -> impl IntoElement + use<R> {
    view()
        .test_id(test_id)
        .w_full()
        .rounded(px(12.0))
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        .overflow_hidden()
        .child(view().mt(px(-1.0)).child(rows))
}

fn notice_banner<M: IntoReactive<SharedString>>(
    test_id: &str,
    message: M,
) -> impl IntoElement + use<M> {
    view()
        .test_id(test_id)
        .px_3()
        .py_2()
        .rounded(px(10.0))
        .bg(ui::status_danger_soft)
        .child(text(message).text_xs().text_color(ui::status_danger_color))
}

/// Every role the hub knows, in `roles.yaml` order; unbound ones can be bound from here.
const ALL_ROLES: [RoleName; 10] = [
    RoleName::Main,
    RoleName::Fallback,
    RoleName::Review,
    RoleName::Triage,
    RoleName::Draft,
    RoleName::CommitCheck,
    RoleName::LensRead,
    RoleName::Dream,
    RoleName::Title,
    RoleName::Patrol,
];
const AGENT_PRESETS: [&str; 3] = ["agy", "claude-agent-acp", "codex"];
const AGENT_OTHER_THAN_PRODUCER: &str = "other_than_producer";
const AGENT_CUSTOM: &str = "__custom__";
const NODE_CHOICES: [(&str, &str); 4] = [
    ("default", "默认"),
    ("seat", "seat"),
    ("any", "any"),
    ("hub", "hub"),
];
/// Session-mode roles (`main`, `fallback`, `review`, `patrol`) never run on the hub account.
const SESSION_NODE_CHOICES: [(&str, &str); 3] =
    [("default", "默认"), ("seat", "seat"), ("any", "any")];
/// A named node: the API can't write one back, so the UI only shows it.
const NODE_NAMED: &str = "named";

/// Roles that read `self/` run on the hub only (hard privacy line, also enforced by the hub).
const fn role_is_hub_only(role: RoleName) -> bool {
    matches!(role, RoleName::LensRead | RoleName::Dream)
}

/// Roles that run a tool-enabled session never run on the hub node (`ut-hub/src/config/roles.rs`).
const fn role_forbids_hub(role: RoleName) -> bool {
    matches!(
        role,
        RoleName::Main | RoleName::Fallback | RoleName::Review | RoleName::Patrol
    )
}

fn node_choices_for(role: RoleName) -> Vec<(&'static str, &'static str)> {
    if role_forbids_hub(role) {
        SESSION_NODE_CHOICES.to_vec()
    } else {
        NODE_CHOICES.to_vec()
    }
}

const fn role_purpose(role: RoleName) -> &'static str {
    match role {
        RoleName::Main => "主对话席位",
        RoleName::Fallback => "主席位不可用时兜底",
        RoleName::Review => "交叉复核产出",
        RoleName::Triage => "消息与邮件语义分拣",
        RoleName::Draft => "外发草稿",
        RoleName::CommitCheck => "提交前检查",
        RoleName::LensRead => "读取个人档案做视角解读",
        RoleName::Dream => "夜间整理与回顾",
        RoleName::Title => "给线程起标题",
        RoleName::Patrol => "只读巡检",
    }
}

fn binding_agent_value(b: &RoleBinding) -> String {
    match &b.agent {
        AgentChoice::Fixed(id) => id.0.clone(),
        AgentChoice::OtherThanProducer(_) => AGENT_OTHER_THAN_PRODUCER.to_owned(),
    }
}

fn binding_node_value(b: Option<&RoleBinding>) -> &'static str {
    match b.and_then(|b| b.node.as_ref()) {
        None => "default",
        Some(NodeSel::Keyword(NodeKeyword::Seat)) => "seat",
        Some(NodeSel::Keyword(NodeKeyword::Any)) => "any",
        Some(NodeSel::Keyword(NodeKeyword::Hub)) => "hub",
        Some(NodeSel::Named(_)) => NODE_NAMED,
    }
}

fn agent_display(value: &str) -> String {
    match value.trim() {
        "" => "选择智能体".to_owned(),
        AGENT_OTHER_THAN_PRODUCER => "与产出方不同（交叉复核）".to_owned(),
        other => other.to_owned(),
    }
}

fn role_agent_options(role: RoleName, current: &str) -> Vec<MenuOption> {
    let mut options: Vec<MenuOption> = AGENT_PRESETS
        .iter()
        .map(|a| MenuOption::new(*a, *a).group("常用智能体"))
        .collect();
    if role == RoleName::Review {
        options.push(
            MenuOption::new(AGENT_OTHER_THAN_PRODUCER, "与产出方不同（交叉复核）").group("复核策略"),
        );
    }
    let current = current.trim();
    if !current.is_empty() && !options.iter().any(|o| o.value == current) {
        options.push(MenuOption::new(current, current).group("当前"));
    }
    options.push(MenuOption::new(AGENT_CUSTOM, "自定义…").group("其他"));
    options
}

fn role_caption(role: RoleName, binding: Option<&RoleBinding>) -> String {
    let purpose = role_purpose(role);
    match binding.and_then(|b| b.note.as_deref()).map(str::trim) {
        Some(note) if !note.is_empty() && note != purpose => format!("{purpose} · {note}"),
        _ => purpose.to_owned(),
    }
}

/// `(role, binding, native tools still open)` — one editable row per role.
type RoleRow = (RoleName, Option<RoleBinding>, bool);

fn rules_section(store: AppStore) -> impl IntoElement {
    let roles = computed(move || {
        store.read(|app| {
            app.session
                .store
                .roles
                .as_ref()
                .map(|r| {
                    ALL_ROLES
                        .iter()
                        .map(|role| {
                            (
                                *role,
                                r.roles.get(role).cloned(),
                                r.native_tools_open.contains(role),
                            )
                        })
                        .collect::<Vec<RoleRow>>()
                })
                .unwrap_or_default()
        })
    });
    let errors = computed(move || {
        store.read(|app| {
            app.session
                .store
                .roles
                .as_ref()
                .map(|r| r.errors.join("；"))
                .unwrap_or_default()
        })
    });
    view()
        .test_id("settings-rules")
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px_1()
                .child(
                    text("roles.yaml 角色映射 · 保存后立即生效")
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::muted_fg),
                )
                .child(
                    text(move || {
                        store.read(|app| {
                            SharedString::from(
                                app.session
                                    .store
                                    .roles
                                    .as_ref()
                                    .map(|r| format!("快照 {}", r.snapshot_id))
                                    .unwrap_or_else(|| "主端还没报来角色快照".to_owned()),
                            )
                        })
                    })
                    .text_xs()
                    .tabular_nums()
                    .text_color(ui::muted_fg),
                ),
        )
        .child(when(
            move || errors.with(|e| !e.is_empty()),
            move || {
                notice_banner("settings-rules-error", move || {
                    SharedString::from(format!("规则文件有错，仍沿用上一份快照：{}", errors.get()))
                })
            },
        ))
        .child(when(
            move || roles.with(|r| r.iter().any(|row| row.2)),
            || {
                calm_banner(
                    "settings-rules-native-tools",
                    "标着「原生工具未关」的角色仍能直接读写本机文件与执行命令；涉及个人档案时请留意隐私边界。",
                )
            },
        ))
        .child(when(
            move || store.read(|app| app.hub_settings_error.is_some()),
            move || {
                notice_banner("hub-settings-error", move || {
                    store.read(|app| {
                        SharedString::from(format!(
                            "主端设置未能生效：{}",
                            calm_error(&redact_ids(
                                app.hub_settings_error.as_deref().unwrap_or("")
                            ))
                        ))
                    })
                })
            },
        ))
        .child(when(
            move || roles.with(Vec::is_empty),
            || empty_state("暂无角色映射"),
        ))
        .child(when(
            move || roles.with(|r| !r.is_empty()),
            move || {
                list_card(
                    "settings-rules-card",
                    each(
                        roles,
                        |row: &RoleRow| row.0,
                        move |row, _| role_row(store, row),
                    ),
                )
            },
        ))
        .child(view().h(px(12.0)))
        .child(bot_outbound_rules_card(store))
}

const BOT_RULE_CHANNEL_CHOICES: [(ChannelKind, &str); 4] = [
    (ChannelKind::FeishuChat, "飞书群"),
    (ChannelKind::FeishuDm, "飞书私聊"),
    (ChannelKind::GithubComment, "GitHub 评论"),
    (ChannelKind::GitlabComment, "GitLab 评论"),
];

fn bot_channel_label(channel: ChannelKind) -> &'static str {
    match channel {
        ChannelKind::FeishuChat => "飞书群",
        ChannelKind::FeishuDm => "飞书私聊",
        ChannelKind::GithubComment => "GitHub 评论",
        ChannelKind::GitlabComment => "GitLab 评论",
        ChannelKind::Email => "邮件",
    }
}

fn bot_channel_key(channel: ChannelKind) -> &'static str {
    match channel {
        ChannelKind::FeishuChat => "feishu_chat",
        ChannelKind::FeishuDm => "feishu_dm",
        ChannelKind::GithubComment => "github_comment",
        ChannelKind::GitlabComment => "gitlab_comment",
        ChannelKind::Email => "email",
    }
}

fn bot_channel_from_key(key: &str) -> ChannelKind {
    match key {
        "feishu_dm" => ChannelKind::FeishuDm,
        "github_comment" => ChannelKind::GithubComment,
        "gitlab_comment" => ChannelKind::GitlabComment,
        _ => ChannelKind::FeishuChat,
    }
}

fn bot_outbound_rules_card(store: AppStore) -> impl IntoElement {
    let rules = computed(move || store.read(|app| app.bot_outbound_rules.clone()));
    let saving = computed(move || store.read(|app| app.bot_outbound_rules_saving));
    let selected_channel: Signal<ChannelKind> = signal(ChannelKind::FeishuChat);
    let target_draft: Signal<String> = signal(String::new());

    let quick_chats = computed(move || {
        store.read(|app| {
            let existing: std::collections::BTreeSet<String> = app
                .bot_outbound_rules
                .iter()
                .filter(|r| r.channel == ChannelKind::FeishuChat && r.enabled)
                .map(|r| r.target_display.clone())
                .collect();
            app.hub_settings
                .as_ref()
                .map(|h| {
                    h.feishu
                        .known_chats
                        .iter()
                        .filter(|c| c.chat_type != "p2p")
                        .filter(|c| {
                            let label = chat_display_name(c);
                            !label.is_empty()
                                && label != "未命名会话"
                                && !existing.contains(&label)
                        })
                        .take(6)
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });

    view()
        .test_id("settings-bot-outbound-rules")
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px_1()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text("Bot 免批外发白名单")
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::muted_fg),
                        )
                        .child(pill_badge(
                            move || {
                                rules.with(|list| {
                                    let enabled = list.iter().filter(|r| r.enabled).count();
                                    SharedString::from(format!(
                                        "{} 条 · {} 启用",
                                        list.len(),
                                        enabled
                                    ))
                                })
                            },
                            false,
                        )),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(when(
                            move || saving.get(),
                            || pill_badge("保存中…", false),
                        ))
                        .child(quiet_button(
                            "bot-rules-refresh-btn",
                            "刷新",
                            || false,
                            move || {
                                store.read(|app| {
                                    app.bot_outbound_rules_loading
                                        || !app.session.connection.state().is_connected()
                                })
                            },
                            move || store.refresh_bot_outbound_rules(),
                        )),
                ),
        )
        .child(calm_banner(
            "settings-bot-rules-boundary",
            "仅对「以机器人名义」发往以下目标免批直发，无需再手写 ut-project.yaml；「以我名义」始终逐条审批，飞书 @all 群广播与未配独立 Bot 凭证的 Git 评论仍强制审批。",
        ))
        .child(when(
            move || store.read(|app| app.bot_outbound_rules_error.is_some()),
            move || {
                notice_banner("settings-bot-rules-error", move || {
                    store.read(|app| {
                        SharedString::from(format!(
                            "Bot 免批规则未能生效：{}",
                            calm_error(&redact_ids(
                                app.bot_outbound_rules_error.as_deref().unwrap_or("")
                            ))
                        ))
                    })
                })
            },
        ))
        .child(when(
            move || rules.with(Vec::is_empty),
            || empty_state("尚未添加 Bot 免批目标；可在机器人审批卡上点「批准并此后免批」或在下方直接添加"),
        ))
        .child(when(
            move || rules.with(|r| !r.is_empty()),
            move || {
                list_card(
                    "settings-bot-rules-list",
                    each(
                        rules,
                        |r: &BotOutboundRuleView| r.id.clone(),
                        move |r, _| bot_rule_row(store, r, saving),
                    ),
                )
            },
        ))
        .child(when(
            move || quick_chats.with(|q| !q.is_empty()),
            move || {
                view()
                    .test_id("bot-rules-quick-chats")
                    .gap_1p5()
                    .px_1()
                    .child(
                        text("快捷添加已知飞书群（一键免批）")
                            .text_xs()
                            .text_color(ui::muted_fg),
                    )
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .gap_1p5()
                            .child(each(
                                quick_chats,
                                |c: &KnownFeishuChatView| c.key.clone(),
                                move |c, _| {
                                    let chat = c.get_untracked();
                                    let label = chat_display_name(&chat);
                                    let slug = chat_slug(&chat);
                                    let target = label.clone();
                                    quiet_button(
                                        &format!("bot-rule-quick-chat-{slug}"),
                                        format!("+ {label}"),
                                        || false,
                                        move || {
                                            saving.get() || store.read(|app| app.is_unpaired())
                                        },
                                        move || {
                                            let _ = store.add_bot_outbound_rule(
                                                ChannelKind::FeishuChat,
                                                target.clone(),
                                            );
                                        },
                                    )
                                },
                            )),
                    )
            },
        ))
        .child(
            view()
                .test_id("bot-rules-add-form")
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap_2()
                .p_3()
                .rounded(px(10.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(menu_select(
                    "bot-rule-channel-select",
                    "选择 Bot 免批渠道",
                    move || SharedString::from(bot_channel_label(selected_channel.get())),
                    136.0,
                    move || {
                        BOT_RULE_CHANNEL_CHOICES
                            .iter()
                            .map(|(ch, label)| MenuOption::new(bot_channel_key(*ch), *label))
                            .collect()
                    },
                    move || Some(bot_channel_key(selected_channel.get()).to_owned()),
                    move || saving.get() || store.read(|app| app.is_unpaired()),
                    move |val| selected_channel.set(bot_channel_from_key(val)),
                ))
                .child(
                    view().flex_1().min_w(px(180.0)).child(ime_input_field(
                        "bot-rule-target-input",
                        "输入飞书群名 / 人名，或 GitHub/GitLab 仓库（owner/repo）…",
                        move || saving.get() || store.read(|app| app.is_unpaired()),
                        move || target_draft.get(),
                        move |v| target_draft.set(v.to_owned()),
                        move |_| {
                            let val = target_draft.get_untracked();
                            if store.add_bot_outbound_rule(selected_channel.get_untracked(), val) {
                                target_draft.set(String::new());
                            }
                        },
                    )),
                )
                .child(action_button(
                    "bot-rule-add-btn",
                    "添加免批",
                    true,
                    move || {
                        saving.get()
                            || target_draft.with(|s| s.trim().is_empty())
                            || store.read(|app| app.is_unpaired())
                    },
                    move || {
                        let val = target_draft.get_untracked();
                        if store.add_bot_outbound_rule(selected_channel.get_untracked(), val) {
                            target_draft.set(String::new());
                        }
                    },
                )),
        )
}

fn bot_rule_row(
    store: AppStore,
    rule: ReadSignal<BotOutboundRuleView>,
    saving: Memo<bool>,
) -> impl IntoElement {
    let id = rule.with_untracked(|r| r.id.clone());
    let id_toggle = id.clone();
    let id_delete = id.clone();
    let row_test_id = format!("bot-rule-row-{id}");
    let toggle_test_id = format!("bot-rule-toggle-{id}");
    let delete_test_id = format!("bot-rule-delete-{id}");

    view()
        .test_id(&row_test_id)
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
                .gap_1()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(pill_badge(
                            move || {
                                rule.with(|r| SharedString::from(bot_channel_label(r.channel)))
                            },
                            false,
                        ))
                        .child(
                            text(move || {
                                rule.with(|r| SharedString::from(redact_ids(&r.target_display)))
                            })
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::fg),
                        )
                        .child(when(
                            move || rule.with(|r| r.blocked_missing_bot_creds),
                            || pill_badge("缺独立 Bot 凭证，仍需审批", false),
                        )),
                )
                .child(
                    text(move || {
                        rule.with(|r| {
                            let via = match r.granted_via.as_str() {
                                "approval_card" => "来自审批卡一键放宽",
                                "settings" => "来自设置页添加",
                                _ => "主人已放宽",
                            };
                            let state = if r.enabled {
                                "已启用免批"
                            } else {
                                "已暂停（恢复审批）"
                            };
                            SharedString::from(format!("{state} · {via}"))
                        })
                    })
                    .text_xs()
                    .text_color(ui::muted_fg),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                .child(toggle_switch(
                    &toggle_test_id,
                    "启用该目标的 Bot 免批外发",
                    move || rule.with(|r| r.enabled),
                    move |on| store.toggle_bot_outbound_rule(id_toggle.clone(), on),
                ))
                .child(quiet_button(
                    &delete_test_id,
                    "移除",
                    || false,
                    move || saving.get() || store.read(|app| app.is_unpaired()),
                    move || store.delete_bot_outbound_rule(id_delete.clone()),
                )),
        )
}

fn role_row(store: AppStore, row: ReadSignal<RoleRow>) -> impl IntoElement {
    // Rows are keyed by role, which never changes for the row.
    let role = row.with_untracked(|r| r.0);
    let name = format_role_name(role);
    let hub_only = role_is_hub_only(role);
    // Drafts: `None` = untouched, the control follows the live binding.
    let agent_draft: Signal<Option<String>> = signal(None);
    let model_draft: Signal<Option<String>> = signal(None);
    let node_draft: Signal<Option<&'static str>> = signal(None);
    let custom_agent = signal(false);
    // Tracks the tuple last submitted to the hub so drafts clear once the live binding catches up
    // (preserving typed input if the hub rejects the save, while preventing stale shadowed drafts).
    let last_submitted: Signal<Option<(String, String, &'static str)>> = signal(None);

    let current_agent =
        move || row.with(|r| r.1.as_ref().map(binding_agent_value).unwrap_or_default());
    let current_model =
        move || row.with(|r| r.1.as_ref().and_then(|b| b.model.clone()).unwrap_or_default());
    let current_node = move || row.with(|r| binding_node_value(r.1.as_ref()));
    effect(move || {
        let live = (current_agent(), current_model(), current_node());
        let matched = last_submitted.with(|s| {
            s.as_ref().is_some_and(|(a, m, n)| {
                live.0 == *a && live.1 == *m && (hub_only || live.2 == *n)
            })
        });
        if matched {
            agent_draft.set(None);
            model_draft.set(None);
            node_draft.set(None);
            custom_agent.set(false);
            last_submitted.set(None);
        }
    });
    let agent = move || agent_draft.get().unwrap_or_else(current_agent);
    let model = move || model_draft.get().unwrap_or_else(current_model);
    let node = move || {
        if hub_only {
            "hub"
        } else {
            node_draft.get().unwrap_or_else(current_node)
        }
    };
    let saving = move || store.read(|app| app.role_saving == Some(role));
    let dirty = move || {
        agent().trim() != current_agent()
            || model().trim() != current_model()
            || (!hub_only && node() != current_node())
    };
    let can_save = move || {
        dirty()
            && !saving()
            && !agent().trim().is_empty()
            && node() != NODE_NAMED
            && !store.read(|app| app.is_unpaired())
    };
    let save = move || {
        if !can_save() {
            return;
        }
        let agent_val = agent().trim().to_owned();
        let model_val = model().trim().to_owned();
        let node_sel = node();
        let node = match node_sel {
            "default" => None,
            n => Some(n.to_owned()),
        };
        last_submitted.set(Some((agent_val.clone(), model_val.clone(), node_sel)));
        store.update_role_binding(
            role,
            agent_val,
            (!model_val.is_empty()).then_some(model_val),
            node,
        );
    };

    view()
        .test_id(&format!("rule-role-{name}"))
        .px_4()
        .py_3()
        .gap_2()
        .border_t_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_0p5()
                        .child(
                            text(name)
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .font_family("ui-monospace")
                                .text_color(ui::fg),
                        )
                        .child(
                            text(move || row.with(|r| SharedString::from(role_caption(r.0, r.1.as_ref()))))
                                .text_xs()
                                .number_of_lines(1)
                                .text_color(ui::muted_fg),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .flex_shrink_0()
                        .child(view().test_id(&format!("rule-current-{name}")).child(
                            text(move || {
                                row.with(|r| {
                                    SharedString::from(
                                        r.1.as_ref()
                                            .map_or_else(|| "未绑定".to_owned(), format_role_binding),
                                    )
                                })
                            })
                            .text_xs()
                            .font_family("ui-monospace")
                            .text_color(ui::muted_fg),
                        ))
                        .child(when(
                            move || row.with(|r| r.2),
                            || {
                                view()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(ui::status_pending_soft)
                                    .child(
                                        text("原生工具未关")
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ui::status_pending_color),
                                    )
                            },
                        )),
                ),
        )
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(menu_select(
                    &format!("rule-agent-{name}"),
                    "角色智能体",
                    move || {
                        SharedString::from(if custom_agent.get() {
                            "自定义…".to_owned()
                        } else {
                            agent_display(&agent())
                        })
                    },
                    180.0,
                    move || role_agent_options(role, &current_agent()),
                    move || {
                        Some(if custom_agent.get() {
                            AGENT_CUSTOM.to_owned()
                        } else {
                            agent()
                        })
                    },
                    || false,
                    move |v: &str| {
                        if v == AGENT_CUSTOM {
                            custom_agent.set(true);
                            agent_draft.set(Some(String::new()));
                        } else {
                            custom_agent.set(false);
                            agent_draft.set(Some(v.to_owned()));
                        }
                    },
                ))
                .child(when(
                    move || custom_agent.get(),
                    move || {
                        inline_input(
                            150.0,
                            ime_input_field(
                                &format!("rule-agent-custom-{name}"),
                                "智能体标识",
                                || false,
                                move || agent_draft.get().unwrap_or_default(),
                                move |v| agent_draft.set(Some(v.to_owned())),
                                move |_| save(),
                            ),
                        )
                    },
                ))
                .child(inline_input(
                    170.0,
                    ime_input_field(
                        &format!("rule-model-{name}"),
                        "模型（留空用默认）",
                        || false,
                        model,
                        move |v| model_draft.set(Some(v.to_owned())),
                        move |_| save(),
                    ),
                ))
                .child(when(
                    move || hub_only,
                    move || {
                        view()
                            .test_id(&format!("rule-node-lock-{name}"))
                            .px_2()
                            .py_1()
                            .rounded_full()
                            .border_1()
                            .border_color(ui::border_color)
                            .bg(ui::muted_bg)
                            .child(
                                text("仅主端 hub · self/ 隐私红线")
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ui::muted_fg),
                            )
                    },
                ))
                .child(when(
                    move || !hub_only,
                    move || {
                        segmented_control(
                            &format!("rule-node-{name}"),
                            node_choices_for(role),
                            node,
                            move |id| node_draft.set(Some(id)),
                        )
                    },
                ))
                .child(action_button(
                    &format!("rule-save-{name}"),
                    move || SharedString::from(if saving() { "保存中…" } else { "保存" }),
                    true,
                    move || !can_save(),
                    save,
                )),
        )
        .child(when(
            move || !hub_only && node() == NODE_NAMED,
            move || {
                text(if role_forbids_hub(role) {
                    "这个角色绑定了指定节点；这里可改成 默认 / seat / any，指定节点请在 roles.yaml 里维护。"
                } else {
                    "这个角色绑定了指定节点；这里可改成 默认 / seat / any / hub，指定节点请在 roles.yaml 里维护。"
                })
                .text_xs()
                .text_color(ui::muted_fg)
            },
        ))
}

// ---------------------------------------------------------------- 浏览器协作（Browser MCP）

/// A browser tool server enabled in an agent profile counts as switched on; locally installed
/// command-line tools alone do not (node injection stays off until asked for).
fn browser_mcp_configured(status: &BrowserMcpStatusView) -> bool {
    status.entries.iter().any(|e| e.kind == "mcp" && e.enabled)
}

fn browser_mcp_summary(status: Option<&BrowserMcpStatusView>, loading: bool) -> String {
    match status {
        None if loading => "正在检测本机浏览器工具…".to_owned(),
        None => "还没有检测过".to_owned(),
        Some(s) if browser_mcp_configured(s) => {
            let names: Vec<&str> = s
                .entries
                .iter()
                .filter(|e| e.kind == "mcp" && e.enabled)
                .map(|e| e.name.as_str())
                .collect();
            format!("代理配置已接入 {}（节点端主动注入单独控制）", names.join("、"))
        }
        Some(_) => "代理配置未接入浏览器 MCP；节点端主动注入默认关闭".to_owned(),
    }
}

fn browser_entry_dot(e: &BrowserMcpEntryView) -> AdaptiveColor {
    if e.installed && e.enabled {
        ui::status_online_color()
    } else if e.installed {
        ui::status_pending_color()
    } else {
        ui::muted_fg()
    }
}

fn browser_mcp_group(store: AppStore) -> impl IntoElement {
    let status = computed(move || store.read(|app| app.browser_mcp_status.clone()));
    let loading = computed(move || store.read(|app| app.browser_mcp_loading));
    let configured =
        computed(move || status.with(|s| s.as_ref().is_some_and(browser_mcp_configured)));
    let entries = computed(move || {
        status.with(|s| s.as_ref().map(|s| s.entries.clone()).unwrap_or_default())
    });
    let installed = computed(move || entries.with(|e| e.iter().filter(|e| e.installed).count()));
    let ready = computed(move || status.with(|s| s.as_ref().map_or(0, |s| s.ready_count)));

    let status_row = settings_row(
        "settings-browser-mcp-status",
        "接入状态",
        move || {
            let loading = loading.get();
            status.with(|s| SharedString::from(browser_mcp_summary(s.as_ref(), loading)))
        },
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                view()
                    .test_id("settings-browser-mcp-state")
                    .child(pill_badge(
                        move || {
                            SharedString::from(if configured.get() {
                                "代理配置已接入"
                            } else {
                                "未接入代理"
                            })
                        },
                        false,
                    )),
            )
            .child(quiet_button(
                "settings-browser-mcp-refresh",
                move || {
                    SharedString::from(if loading.get() {
                        "检测中…"
                    } else {
                        "刷新检测"
                    })
                },
                || false,
                move || {
                    loading.get()
                        || store.read(|app| !app.session.connection.state().is_connected())
                },
                move || store.refresh_browser_mcp_status(),
            )),
    );

    let tools_row = view()
        .test_id("settings-browser-mcp-tools")
        .px_4()
        .py_3()
        .gap_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_4()
                .child(
                    text("本机浏览器工具")
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::fg),
                )
                .child(pill_badge(
                    move || SharedString::from(format!("{} 个可用", ready.get())),
                    false,
                )),
        )
        .child(when(
            move || installed.get() == 0,
            || {
                text("未检测到本机浏览器自动化工具")
                    .test_id("settings-browser-mcp-empty")
                    .text_xs()
                    .text_color(ui::muted_fg)
            },
        ))
        .child(each(
            entries,
            |e: &BrowserMcpEntryView| e.name.clone(),
            |entry, _| {
                let id = sanitize_id(&entry.get_untracked().name);
                view()
                    .test_id(&format!("settings-browser-mcp-tool-{id}"))
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(status_dot(move || entry.with(browser_entry_dot)))
                    .child(
                        text(move || entry.with(|e| SharedString::from(e.name.clone())))
                            .text_xs()
                            .font_family("ui-monospace")
                            .text_color(ui::fg),
                    )
                    .child(
                        text(move || entry.with(|e| SharedString::from(e.status_label.clone())))
                            .flex_1()
                            .min_w(px(0.0))
                            .text_xs()
                            .number_of_lines(1)
                            .text_color(ui::muted_fg),
                    )
            },
        ))
        .into_element();

    let policy_row = view()
        .test_id("settings-browser-mcp-policy")
        .px_4()
        .py_3()
        .gap_1()
        .child(
            text("安全边界")
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ui::fg),
        )
        .child(
            text("节点端浏览器主动注入默认关闭，仅在你显式开启后生效，且只读巡检、群聊和非你本人的会话会自动拒绝；代理配置里手动启用的服务请自行控制作用范围。")
                .text_xs()
                .text_color(ui::muted_fg),
        )
        .child(when(
            move || status.with(|s| s.as_ref().is_some_and(|s| !s.opt_in_note.trim().is_empty())),
            move || {
                text(move || {
                    status.with(|s| {
                        SharedString::from(
                            s.as_ref().map(|s| s.opt_in_note.clone()).unwrap_or_default(),
                        )
                    })
                })
                .test_id("settings-browser-mcp-note")
                .text_xs()
                .text_color(ui::muted_fg)
            },
        ))
        .into_element();

    settings_group(
        "settings-browser-mcp-group",
        "浏览器协作（Browser MCP）",
        vec![status_row, tools_row, policy_row],
    )
}

// ---------------------------------------------------------------- 外部数据源

fn source_dot(s: &ExternalSourceStatusView) -> AdaptiveColor {
    if !s.enabled || s.last_run_at.is_none() {
        ui::status_pending_color()
    } else if s.ok && s.error.is_none() {
        ui::status_online_color()
    } else {
        ui::status_danger_color()
    }
}

fn format_interval(secs: u64) -> String {
    if secs >= 3_600 && secs.is_multiple_of(3_600) {
        format!("每 {} 小时", secs / 3_600)
    } else if secs >= 60 {
        format!("每 {} 分钟", secs / 60)
    } else {
        format!("每 {secs} 秒")
    }
}

fn source_meta(s: &ExternalSourceStatusView, offset_minutes: i32) -> String {
    let mut parts = Vec::new();
    if !s.enabled {
        parts.push("已停用".to_owned());
    }
    if let Some(i) = s.interval_secs {
        parts.push(format_interval(i));
    }
    parts.push(match s.last_run_at {
        Some(ts) => format!("上次 {}", format_clock(ts, offset_minutes)),
        None => "尚未运行".to_owned(),
    });
    parts.push(format!(
        "拉取 {} · 新增 {} · 更新 {} · 累计写入 {}",
        s.fetched, s.added, s.updated, s.total_written
    ));
    parts.join(" · ")
}

/// Calm one-line error: first line, trimmed to a readable length.
fn calm_error(err: &str) -> String {
    let line = err.lines().next().unwrap_or("").trim();
    let mut out: String = line.chars().take(120).collect();
    if line.chars().count() > 120 {
        out.push('…');
    }
    out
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

fn sources_section(store: AppStore) -> impl IntoElement {
    let sources = computed(move || {
        store.read(|app| {
            app.sources_status
                .as_ref()
                .map(|r| r.sources.clone())
                .unwrap_or_default()
        })
    });
    let configured =
        computed(move || store.read(|app| app.sources_status.as_ref().map(|r| r.configured)));
    let syncing = computed(move || store.read(|app| app.sources_syncing));
    view()
        .test_id("settings-sources")
        .gap_4()
        // Summary bar + actions
        .child(
            view()
                .test_id("sources-summary")
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .px_4()
                .py_3()
                .rounded(px(12.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(
                    text(move || {
                        store.read(|app| {
                            SharedString::from(match &app.sources_status {
                                None if app.sources_loading => "正在读取数据源状态…".to_owned(),
                                None => "还没有读取到数据源状态".to_owned(),
                                Some(r) if !r.configured => "未配置外部数据源".to_owned(),
                                Some(r) => {
                                    let enabled = r.sources.iter().filter(|s| s.enabled).count();
                                    let failing = r
                                        .sources
                                        .iter()
                                        .filter(|s| s.enabled && s.last_run_at.is_some() && !s.ok)
                                        .count();
                                    if failing > 0 {
                                        format!("已启用 {enabled} 个数据源 · {failing} 项异常")
                                    } else {
                                        format!("已启用 {enabled} 个数据源 · 全部正常")
                                    }
                                }
                            })
                        })
                    })
                    .flex_1()
                    .min_w(px(0.0))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ui::fg),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .flex_shrink_0()
                        .child(quiet_button(
                            "sources-refresh-btn",
                            "刷新状态",
                            || false,
                            move || {
                                store.read(|app| {
                                    app.sources_loading
                                        || !app.session.connection.state().is_connected()
                                })
                            },
                            move || store.refresh_sources_status(),
                        ))
                        .child(action_button(
                            "sources-sync-btn",
                            move || {
                                SharedString::from(if syncing.get() {
                                    "同步中…"
                                } else {
                                    "立即同步"
                                })
                            },
                            true,
                            move || syncing.get() || store.read(|app| app.is_unpaired()),
                            move || store.sync_sources_now(None),
                        )),
                ),
        )
        .child(when(
            move || store.read(|app| app.sources_error.is_some()),
            move || {
                notice_banner("sources-error", move || {
                    store.read(|app| {
                        SharedString::from(format!(
                            "数据源操作失败：{}",
                            calm_error(app.sources_error.as_deref().unwrap_or(""))
                        ))
                    })
                })
            },
        ))
        .child(when(
            move || {
                store.read(|app| {
                    app.sources_status
                        .as_ref()
                        .is_some_and(|r| r.config_error.is_some())
                })
            },
            move || {
                notice_banner("sources-config-error", move || {
                    store.read(|app| {
                        SharedString::from(format!(
                            "sources.yaml 有错：{}",
                            calm_error(
                                app.sources_status
                                    .as_ref()
                                    .and_then(|r| r.config_error.as_deref())
                                    .unwrap_or("")
                            )
                        ))
                    })
                })
            },
        ))
        .child(when(
            move || configured.get() == Some(false),
            || {
                view()
                    .test_id("sources-empty")
                    .p_6()
                    .gap_1()
                    .items_center()
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(ui::border_color)
                    .child(
                        text("还没有配置外部数据源")
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::fg),
                    )
                    .child(
                        text("在主端数据目录的 config/sources.yaml 里加上邮件、Git 仓库或插件，保存后这里会显示它们的同步状态。")
                            .text_xs()
                            .text_color(ui::muted_fg),
                    )
            },
        ))
        .child(when(
            move || sources.with(|s| !s.is_empty()),
            move || {
                list_card(
                    "sources-list",
                    each(
                        sources,
                        |s: &ExternalSourceStatusView| s.id.clone(),
                        move |src, _| source_row(store, src, syncing),
                    ),
                )
            },
        ))
        .child(sources_config(store))
}

fn source_row(
    store: AppStore,
    src: ReadSignal<ExternalSourceStatusView>,
    syncing: Memo<bool>,
) -> impl IntoElement {
    // Rows are keyed by source id; its id and kind are fixed for the row.
    let (id, kind) = src.with_untracked(|s| (sanitize_id(&s.id), s.kind.clone()));
    let error_id = format!("source-error-{id}");
    view()
        .test_id(&format!("source-row-{id}"))
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .border_t_1()
        .border_color(ui::border_color)
        .child(status_dot(move || src.with(source_dot)))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(move || src.with(|s| SharedString::from(s.label.clone())))
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::fg),
                )
                .child(
                    text(move || {
                        let offset = store.read(|app| app.timeline_utc_offset_minutes);
                        src.with(|s| SharedString::from(source_meta(s, offset)))
                    })
                    .text_xs()
                    .tabular_nums()
                    .number_of_lines(2)
                    .text_color(ui::muted_fg),
                )
                .child(when(
                    move || src.with(|s| s.error.is_some()),
                    move || {
                        text(move || {
                            src.with(|s| {
                                SharedString::from(
                                    s.error.as_deref().map(calm_error).unwrap_or_default(),
                                )
                            })
                        })
                        .test_id(&error_id)
                        .text_xs()
                        .number_of_lines(2)
                        .text_color(ui::status_danger_color)
                    },
                )),
        )
        .child(quiet_button(
            &format!("source-sync-{id}"),
            "同步此类",
            || false,
            move || syncing.get() || store.read(|app| app.is_unpaired()),
            move || store.sync_sources_now(Some(kind.clone())),
        ))
}

// ---------------------------------------------------------------- 外部数据源 · sources.yaml 参数

fn domain_label(domain: &str) -> String {
    match domain {
        "work" => "工作".to_owned(),
        "personal" => "个人".to_owned(),
        other => other.to_owned(),
    }
}

fn mail_kind_label(kind: &str) -> String {
    match kind {
        "lark_cli" | "feishu" | "lark" => "飞书邮箱".to_owned(),
        "imap" => "IMAP".to_owned(),
        other => other.to_owned(),
    }
}

/// `owner/repo` (GitHub) or `group/sub/repo` (GitLab): plain path segments, no spaces, schemes,
/// dot segments, or leading dashes (mirrors hub `runtime_settings` CLI-flag / path guards).
fn valid_repo_path(raw: &str, max_segments: usize) -> bool {
    let trimmed = raw.trim();
    if trimmed.starts_with('-') {
        return false;
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    (2..=max_segments).contains(&parts.len())
        && parts.iter().all(|p| {
            !p.is_empty()
                && *p != "."
                && *p != ".."
                && !p.starts_with('-')
                && p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
}

fn valid_repo_host(raw: &str) -> bool {
    let t = raw.trim();
    t.is_empty()
        || (t.contains('.')
            && !t.starts_with('-')
            && !t.starts_with('.')
            && !t.ends_with('.')
            && t
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':')))
}

fn gitlab_label(repo: &GitlabRepoView) -> String {
    match repo.host.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
        Some(host) => format!("{host}/{}", repo.project),
        None => repo.project.clone(),
    }
}

/// Reads the git block (tracked), with defaults while `sources.yaml` has none.
fn git_read<R>(store: AppStore, f: impl FnOnce(&GitSourceSettingView) -> R) -> R {
    store.read(|app| {
        let fallback = GitSourceSettingView::default();
        let git = app
            .hub_settings
            .as_ref()
            .and_then(|h| h.sources.git.as_ref())
            .unwrap_or(&fallback);
        f(git)
    })
}

fn git_read_untracked<R>(store: AppStore, f: impl FnOnce(&GitSourceSettingView) -> R) -> R {
    store.read_untracked(|app| {
        let fallback = GitSourceSettingView::default();
        let git = app
            .hub_settings
            .as_ref()
            .and_then(|h| h.sources.git.as_ref())
            .unwrap_or(&fallback);
        f(git)
    })
}

fn save_git(store: AppStore, patch: GitSourcePatch) {
    save_hub(
        store,
        HubSettingsPatch {
            git: Some(patch),
            ..HubSettingsPatch::default()
        },
    );
}

fn sources_config(store: AppStore) -> impl IntoElement {
    view()
        .test_id("sources-config")
        .gap_4()
        .pt_2()
        .child(
            view()
                .px_1()
                .gap_0p5()
                .child(
                    text("同步参数")
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg),
                )
                .child(
                    text("写回主端 config/sources.yaml，保存后立即生效；登录信息与命令路径不在这里显示。")
                        .text_xs()
                        .text_color(ui::muted_fg),
                ),
        )
        .child(hub_settings_notices(store))
        .child(when(
            move || store.read(|app| app.hub_settings.is_some()),
            move || {
                view()
                    .gap_6()
                    .child(mail_config(store))
                    .child(git_config(store))
                    .child(plugins_config(store))
            },
        ))
}

fn mail_config(store: AppStore) -> impl IntoElement {
    let accounts = computed(move || {
        store.read(|app| {
            app.hub_settings
                .as_ref()
                .map(|h| h.sources.mail_accounts.clone())
                .unwrap_or_default()
        })
    });
    titled_card(
        "sources-mail-config",
        "邮件同步",
        view()
            .child(hub_row(
                "sources-row-mail-enabled",
                "启用邮件同步",
                "关闭后不再拉取新邮件，已经入库的邮件保留",
                toggle_switch(
                    "sources-mail-enabled-toggle",
                    "启用邮件同步",
                    move || hub_read(store, |h| h.sources.mail_enabled).unwrap_or(false),
                    move |on| {
                        save_hub(
                            store,
                            HubSettingsPatch {
                                mail_enabled: Some(on),
                                ..HubSettingsPatch::default()
                            },
                        );
                    },
                ),
            ))
            .child(hub_row(
                "sources-row-mail-interval",
                "同步间隔",
                "所有邮箱共用的拉取节奏",
                choice_control(
                    "sources-mail-interval",
                    MAIL_INTERVAL_CHOICES,
                    move || hub_read(store, |h| h.sources.mail_interval_secs),
                    move |v| {
                        save_hub(
                            store,
                            HubSettingsPatch {
                                mail_interval_secs: Some(v),
                                ..HubSettingsPatch::default()
                            },
                        );
                    },
                ),
            ))
            .child(each(
                accounts,
                |a: &MailSourceSettingView| a.id.clone(),
                move |acc, _| mail_account_row(store, acc),
            )),
    )
}

fn mail_account_row(store: AppStore, acc: ReadSignal<MailSourceSettingView>) -> AnyElement {
    // Rows are keyed by account id, which never changes for the row.
    let slug = acc.with_untracked(|a| sanitize_id(&a.id));
    hub_row(
        &format!("sources-mail-account-{slug}"),
        move || {
            acc.with(|a| {
                SharedString::from(format!("{}邮箱 · 每次最多拉取", domain_label(&a.domain)))
            })
        },
        move || {
            acc.with(|a| {
                SharedString::from(format!(
                    "{} · {}",
                    mail_kind_label(&a.kind),
                    if a.enabled { "同步中" } else { "已停用" }
                ))
            })
        },
        choice_control(
            &format!("sources-mail-max-fetch-{slug}"),
            MAIL_MAX_FETCH_CHOICES,
            move || Some(acc.with(|a| u64::from(a.max_fetch))),
            move |v| {
                save_hub(
                    store,
                    HubSettingsPatch {
                        mail_accounts: vec![MailAccountPatch {
                            id: acc.with_untracked(|a| a.id.clone()),
                            max_fetch: u32::try_from(v).ok(),
                        }],
                        ..HubSettingsPatch::default()
                    },
                );
            },
        ),
    )
}

fn git_config(store: AppStore) -> impl IntoElement {
    let github = computed(move || git_read(store, |g| g.github_repos.clone()));
    let gitlab = computed(move || git_read(store, |g| g.gitlab_repos.clone()));
    let github_draft = signal(String::new());
    let gitlab_host_draft = signal(String::new());
    let gitlab_draft = signal(String::new());
    let saving = move || store.read(|app| app.hub_settings_saving || app.is_unpaired());
    let add_github = move || {
        let repo = github_draft.get_untracked().trim().to_owned();
        if !valid_repo_path(&repo, 2) {
            return;
        }
        github_draft.set(String::new());
        let mut repos = git_read_untracked(store, |g| g.github_repos.clone());
        if !repos.contains(&repo) {
            repos.push(repo);
            save_git(
                store,
                GitSourcePatch {
                    github_repos: Some(repos),
                    ..GitSourcePatch::default()
                },
            );
        }
    };
    let add_gitlab = move || {
        let project = gitlab_draft.get_untracked().trim().to_owned();
        let host = gitlab_host_draft.get_untracked().trim().to_owned();
        if !valid_repo_path(&project, 8) || !valid_repo_host(&host) {
            return;
        }
        gitlab_draft.set(String::new());
        gitlab_host_draft.set(String::new());
        let entry = GitlabRepoView {
            host: (!host.is_empty()).then_some(host),
            project,
        };
        let mut repos = git_read_untracked(store, |g| g.gitlab_repos.clone());
        if !repos.contains(&entry) {
            repos.push(entry);
            save_git(
                store,
                GitSourcePatch {
                    gitlab_repos: Some(repos),
                    ..GitSourcePatch::default()
                },
            );
        }
    };
    titled_card(
        "sources-git-config",
        "Git 同步",
        view()
            .child(hub_row(
                "sources-row-git-enabled",
                "启用 Git 同步",
                "只读拉取提交、合并请求与议题，写进项目时间线",
                toggle_switch(
                    "sources-git-enabled-toggle",
                    "启用 Git 同步",
                    move || git_read(store, |g| g.enabled),
                    move |on| {
                        save_git(
                            store,
                            GitSourcePatch {
                                enabled: Some(on),
                                ..GitSourcePatch::default()
                            },
                        );
                    },
                ),
            ))
            .child(hub_row(
                "sources-row-git-scan",
                "扫描本地项目仓库",
                "自动带上已绑定项目目录里的 Git 仓库，不用逐个填写",
                toggle_switch(
                    "sources-git-scan-toggle",
                    "扫描本地项目仓库",
                    move || git_read(store, |g| g.scan_local_projects),
                    move |on| {
                        save_git(
                            store,
                            GitSourcePatch {
                                scan_local_projects: Some(on),
                                ..GitSourcePatch::default()
                            },
                        );
                    },
                ),
            ))
            .child(hub_row(
                "sources-row-git-interval",
                "同步间隔",
                "多久检查一次仓库动态",
                choice_control(
                    "sources-git-interval",
                    GIT_INTERVAL_CHOICES,
                    move || Some(git_read(store, |g| g.interval_secs)),
                    move |v| {
                        save_git(
                            store,
                            GitSourcePatch {
                                interval_secs: Some(v),
                                ..GitSourcePatch::default()
                            },
                        );
                    },
                ),
            ))
            .child(hub_row(
                "sources-row-git-lookback",
                "回看天数",
                "首次同步或补拉时往回看多久",
                choice_control(
                    "sources-git-lookback",
                    GIT_LOOKBACK_CHOICES,
                    move || Some(git_read(store, |g| u64::from(g.lookback_days))),
                    move |v| {
                        save_git(
                            store,
                            GitSourcePatch {
                                lookback_days: u32::try_from(v).ok(),
                                ..GitSourcePatch::default()
                            },
                        );
                    },
                ),
            ))
            .child(repo_list_row(
                "sources-row-github",
                "GitHub 仓库",
                "按 owner/repo 填写",
                view()
                    .test_id("sources-github-chips")
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .child(each(
                        github,
                        |r: &String| r.clone(),
                        move |repo, _| {
                            // Keyed by the repo path itself.
                            let slug = repo.with_untracked(|r| sanitize_id(r));
                            removable_chip(
                                &format!("sources-github-chip-{slug}"),
                                &format!("sources-github-remove-{slug}"),
                                move || repo.with(|r| SharedString::from(r.clone())),
                                saving,
                                move || {
                                    let gone = repo.with_untracked(Clone::clone);
                                    let repos = git_read_untracked(store, |g| {
                                        g.github_repos
                                            .iter()
                                            .filter(|r| **r != gone)
                                            .cloned()
                                            .collect::<Vec<_>>()
                                    });
                                    save_git(
                                        store,
                                        GitSourcePatch {
                                            github_repos: Some(repos),
                                            ..GitSourcePatch::default()
                                        },
                                    );
                                },
                            )
                        },
                    ))
                    .child(when(
                        move || github.with(Vec::is_empty),
                        || {
                            text("还没有添加 GitHub 仓库")
                                .test_id("sources-github-empty")
                                .text_xs()
                                .text_color(ui::muted_fg)
                        },
                    )),
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(inline_input(
                        240.0,
                        ime_input_field(
                            "sources-github-input",
                            "owner/repo",
                            || false,
                            move || github_draft.get(),
                            move |v| github_draft.set(v.to_owned()),
                            move |_| add_github(),
                        ),
                    ))
                    .child(action_button(
                        "sources-github-add-btn",
                        "添加",
                        false,
                        move || saving() || !github_draft.with(|d| valid_repo_path(d, 2)),
                        add_github,
                    )),
            ))
            .child(repo_list_row(
                "sources-row-gitlab",
                "GitLab 仓库",
                "按 group/repo 填写；自建实例再填主机名",
                view()
                    .test_id("sources-gitlab-chips")
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .child(each(
                        gitlab,
                        gitlab_label,
                        move |repo, _| {
                            // Keyed by host + path, fixed for the row.
                            let slug = repo.with_untracked(|r| sanitize_id(&gitlab_label(r)));
                            removable_chip(
                                &format!("sources-gitlab-chip-{slug}"),
                                &format!("sources-gitlab-remove-{slug}"),
                                move || repo.with(|r| SharedString::from(gitlab_label(r))),
                                saving,
                                move || {
                                    let gone = repo.with_untracked(Clone::clone);
                                    let repos = git_read_untracked(store, |g| {
                                        g.gitlab_repos
                                            .iter()
                                            .filter(|r| **r != gone)
                                            .cloned()
                                            .collect::<Vec<_>>()
                                    });
                                    save_git(
                                        store,
                                        GitSourcePatch {
                                            gitlab_repos: Some(repos),
                                            ..GitSourcePatch::default()
                                        },
                                    );
                                },
                            )
                        },
                    ))
                    .child(when(
                        move || gitlab.with(Vec::is_empty),
                        || {
                            text("还没有添加 GitLab 仓库")
                                .test_id("sources-gitlab-empty")
                                .text_xs()
                                .text_color(ui::muted_fg)
                        },
                    )),
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(inline_input(
                        180.0,
                        ime_input_field(
                            "sources-gitlab-host-input",
                            "主机名（可选）",
                            || false,
                            move || gitlab_host_draft.get(),
                            move |v| gitlab_host_draft.set(v.to_owned()),
                            move |_| add_gitlab(),
                        ),
                    ))
                    .child(inline_input(
                        220.0,
                        ime_input_field(
                            "sources-gitlab-input",
                            "group/repo",
                            || false,
                            move || gitlab_draft.get(),
                            move |v| gitlab_draft.set(v.to_owned()),
                            move |_| add_gitlab(),
                        ),
                    ))
                    .child(action_button(
                        "sources-gitlab-add-btn",
                        "添加",
                        false,
                        move || {
                            saving()
                                || !gitlab_draft.with(|d| valid_repo_path(d, 8))
                                || !gitlab_host_draft.with(|h| valid_repo_host(h))
                        },
                        add_gitlab,
                    )),
            )),
    )
}

/// A card row with a title, chips and an add line stacked (too wide for a right-hand control).
fn repo_list_row<C: IntoElement, A: IntoElement>(
    test_id: &str,
    title: &'static str,
    description: &'static str,
    chips: C,
    add_line: A,
) -> impl IntoElement + use<C, A> {
    view()
        .test_id(test_id)
        .border_t_1()
        .border_color(ui::border_color)
        .px_4()
        .py_3()
        .gap_2()
        .child(
            view()
                .gap_0p5()
                .child(
                    text(title)
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::fg),
                )
                .child(text(description).text_xs().text_color(ui::muted_fg)),
        )
        .child(chips)
        .child(add_line)
}

fn plugins_config(store: AppStore) -> impl IntoElement {
    let plugins = computed(move || {
        store.read(|app| {
            app.hub_settings
                .as_ref()
                .map(|h| h.sources.plugins.clone())
                .unwrap_or_default()
        })
    });
    titled_card(
        "sources-plugins-config",
        "只读外部插件",
        view()
            .child(each(
                plugins,
                |p: &PluginSourceSettingView| p.id.clone(),
                move |plugin, _| plugin_row(store, plugin),
            ))
            .child(when(
                move || plugins.with(Vec::is_empty),
                || {
                    view()
                        .test_id("sources-plugins-empty")
                        .border_t_1()
                        .border_color(ui::border_color)
                        .px_4()
                        .py_3()
                        .child(text("还没有配置只读插件").text_xs().text_color(ui::muted_fg))
                },
            ))
            .child(
                view()
                    .test_id("sources-plugins-note")
                    .border_t_1()
                    .border_color(ui::border_color)
                    .px_4()
                    .py_3()
                    .child(
                        text("插件的启动命令（command）与环境变量（env）只能在主端 sources.yaml 里手工维护，界面不会读取或显示它们。")
                            .text_xs()
                            .text_color(ui::muted_fg),
                    ),
            ),
    )
}

fn plugin_row(store: AppStore, plugin: ReadSignal<PluginSourceSettingView>) -> AnyElement {
    // Rows are keyed by plugin id, which never changes for the row.
    let slug = plugin.with_untracked(|p| sanitize_id(&p.id));
    let save = move |patch: PluginSourcePatch| {
        save_hub(
            store,
            HubSettingsPatch {
                plugins: vec![patch],
                ..HubSettingsPatch::default()
            },
        );
    };
    hub_row(
        &format!("sources-plugin-{slug}"),
        move || plugin.with(|p| SharedString::from(p.id.clone())),
        move || {
            plugin.with(|p| {
                SharedString::from(format!(
                    "{} · 只读 · {}",
                    domain_label(&p.domain),
                    if p.enabled { "运行中" } else { "已停用" }
                ))
            })
        },
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(choice_control(
                &format!("sources-plugin-interval-{slug}"),
                PLUGIN_INTERVAL_CHOICES,
                move || Some(plugin.with(|p| p.interval_secs)),
                move |v| {
                    save(PluginSourcePatch {
                        id: plugin.with_untracked(|p| p.id.clone()),
                        enabled: None,
                        interval_secs: Some(v),
                    });
                },
            ))
            .child(toggle_switch(
                &format!("sources-plugin-toggle-{slug}"),
                "启用只读插件",
                move || plugin.with(|p| p.enabled),
                move |on| {
                    save(PluginSourcePatch {
                        id: plugin.with_untracked(|p| p.id.clone()),
                        enabled: Some(on),
                        interval_secs: None,
                    });
                },
            )),
    )
}

// ---------------------------------------------------------------- 主端热生效设置（共用）

/// `(segment id, label, value)` choices for a hub setting shown as a segmented control.
type Choices = &'static [(&'static str, &'static str, u64)];

const FEISHU_INTERVAL_CHOICES: Choices = &[
    ("60", "60s", 60),
    ("120", "120s", 120),
    ("300", "300s", 300),
    ("600", "600s", 600),
];
const TRIAGE_INTERVAL_CHOICES: Choices = &[
    ("30", "30s", 30),
    ("60", "60s", 60),
    ("120", "120s", 120),
    ("300", "300s", 300),
];
const TRIAGE_BATCH_CHOICES: Choices = &[("20", "20", 20), ("50", "50", 50), ("100", "100", 100)];
const MAIL_INTERVAL_CHOICES: Choices = &[
    ("120", "2 分钟", 120),
    ("300", "5 分钟", 300),
    ("600", "10 分钟", 600),
    ("1800", "30 分钟", 1_800),
];
const MAIL_MAX_FETCH_CHOICES: Choices = &[
    ("20", "20", 20),
    ("30", "30", 30),
    ("50", "50", 50),
    ("100", "100", 100),
];
const GIT_INTERVAL_CHOICES: Choices = &[
    ("300", "5 分钟", 300),
    ("600", "10 分钟", 600),
    ("1800", "30 分钟", 1_800),
];
const GIT_LOOKBACK_CHOICES: Choices = &[
    ("3", "3 天", 3),
    ("7", "7 天", 7),
    ("14", "14 天", 14),
    ("30", "30 天", 30),
];
const PLUGIN_INTERVAL_CHOICES: Choices = &[
    ("600", "10 分钟", 600),
    ("1800", "30 分钟", 1_800),
    ("3600", "60 分钟", 3_600),
];

fn choice_options(choices: Choices) -> Vec<(&'static str, &'static str)> {
    choices.iter().map(|(id, label, _)| (*id, *label)).collect()
}

/// Segment id for `value`; `""` (nothing lit) when the hub holds a value off the presets.
fn choice_id(choices: Choices, value: u64) -> &'static str {
    choices.iter().find(|c| c.2 == value).map_or("", |c| c.0)
}

fn choice_value(choices: Choices, id: &str) -> Option<u64> {
    choices.iter().find(|c| c.0 == id).map(|c| c.2)
}

/// A segmented control over numeric presets; `current` is read reactively.
fn choice_control<G, P>(
    test_id: &str,
    choices: Choices,
    current: G,
    on_pick: P,
) -> impl IntoElement + use<G, P>
where
    G: Fn() -> Option<u64> + 'static,
    P: Fn(u64) + Copy + 'static,
{
    segmented_control(
        test_id,
        choice_options(choices),
        move || current().map_or("", |v| choice_id(choices, v)),
        move |id| {
            if let Some(v) = choice_value(choices, id) {
                on_pick(v);
            }
        },
    )
}

/// Reads one value off the live hub settings (tracked); `None` until the hub has answered.
fn hub_read<R>(store: AppStore, f: impl FnOnce(&HubSettingsView) -> R) -> Option<R> {
    store.read(|app| app.hub_settings.as_ref().map(f))
}

fn save_hub(store: AppStore, patch: HubSettingsPatch) {
    store.update_hub_settings(patch);
}

/// Feishu internal ids (`oc_` chats, `ou_` users, `om_` messages, `on_` union ids) never reach
/// the screen: the UI speaks in chat names.
fn is_internal_id(raw: &str) -> bool {
    let t = raw.trim();
    t.len() > 5 && ["oc_", "ou_", "om_", "on_"].iter().any(|p| t.starts_with(p))
}

/// Replaces any Feishu internal id inside free text (hub errors) with a neutral marker.
fn redact_ids(raw: &str) -> String {
    fn flush(token: &mut String, out: &mut String) {
        if is_internal_id(token) {
            out.push_str("[已隐藏]");
        } else {
            out.push_str(token);
        }
        token.clear();
    }
    let mut out = String::with_capacity(raw.len());
    let mut token = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            token.push(c);
        } else {
            flush(&mut token, &mut out);
            out.push(c);
        }
    }
    flush(&mut token, &mut out);
    out
}

/// Element-id slug for a human-readable name (CJK kept, separators folded to `-`).
fn name_slug(raw: &str) -> String {
    let slug: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if slug.is_empty() {
        "unnamed".to_owned()
    } else {
        slug
    }
}

/// Short stable fingerprint, so an element id never carries an internal id verbatim.
fn short_hash(raw: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in raw.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

fn format_ago(now: i64, ts: i64) -> String {
    let secs = (now - ts).max(0) / 1_000;
    match secs {
        0..=59 => "刚刚".to_owned(),
        60..=3_599 => format!("{} 分钟前", secs / 60),
        3_600..=86_399 => format!("{} 小时前", secs / 3_600),
        _ => format!("{} 天前", secs / 86_400),
    }
}

fn format_when(ts: i64, offset: i32, today: i64) -> String {
    format!(
        "{} {}",
        format_day_label(local_day(ts, offset), today),
        format_clock(ts, offset)
    )
}

/// Amber notice for states that need attention but aren't failures (shadow mode, env override).
fn calm_banner<M: IntoReactive<SharedString>>(
    test_id: &str,
    message: M,
) -> impl IntoElement + use<M> {
    view()
        .test_id(test_id)
        .px_3()
        .py_2()
        .rounded(px(10.0))
        .bg(ui::status_pending_soft)
        .child(text(message).text_xs().text_color(ui::status_pending_color))
}

/// The failed-write banner plus a quiet placeholder while the hub hasn't answered yet.
fn hub_settings_notices(store: AppStore) -> impl IntoElement {
    view()
        .gap_2()
        .child(when(
            move || store.read(|app| app.hub_settings_error.is_some()),
            move || {
                notice_banner("hub-settings-error", move || {
                    store.read(|app| {
                        SharedString::from(format!(
                            "主端设置未能生效：{}",
                            calm_error(&redact_ids(
                                app.hub_settings_error.as_deref().unwrap_or("")
                            ))
                        ))
                    })
                })
            },
        ))
        .child(when(
            move || store.read(|app| app.hub_settings.is_none()),
            move || {
                text(move || {
                    store.read(|app| {
                        SharedString::from(if app.hub_settings_loading {
                            "正在读取主端设置…"
                        } else {
                            "连接主端后可在这里调整；改动保存后立即生效，无需重启主端。"
                        })
                    })
                })
                .test_id("hub-settings-placeholder")
                .px_1()
                .text_xs()
                .text_color(ui::muted_fg)
            },
        ))
}

fn hub_saving_pill(store: AppStore) -> impl IntoElement {
    when(
        move || store.read(|app| app.hub_settings_saving),
        || {
            view()
                .test_id("hub-settings-saving")
                .child(pill_badge("保存中…", false))
        },
    )
}

/// Bordered one-line summary with trailing actions (same card as `sources-summary`).
fn summary_bar<L: IntoReactive<SharedString>, T: IntoElement>(
    test_id: &str,
    label: L,
    trailing: T,
) -> impl IntoElement + use<L, T> {
    view()
        .test_id(test_id)
        .flex_row()
        .items_center()
        .justify_between()
        .gap_3()
        .px_4()
        .py_3()
        .rounded(px(12.0))
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        .child(
            text(label)
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ui::fg),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                .child(trailing),
        )
}

/// A [`settings_row`] for a [`list_card`] (rows there carry their own top hairline).
fn hub_row<T, D>(test_id: &str, title: T, description: D, control: impl IntoElement) -> AnyElement
where
    T: IntoReactive<SharedString>,
    D: IntoReactive<SharedString>,
{
    view()
        .border_t_1()
        .border_color(ui::border_color)
        .child(settings_row(test_id, title, description, control))
        .into_element()
}

/// A quiet group title over a [`list_card`], for cards that mix fixed and reactive rows.
fn titled_card<R: IntoElement>(
    test_id: &str,
    title: &'static str,
    rows: R,
) -> impl IntoElement + use<R> {
    view()
        .w_full()
        .gap_2()
        .child(
            text(title)
                .px_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::muted_fg),
        )
        .child(list_card(test_id, rows))
}

/// Fixed-width wrapper for an inline single-line input inside a row.
fn inline_input<E: IntoElement>(width: f32, input: E) -> impl IntoElement + use<E> {
    view().w(px(width)).flex_row().child(input)
}

/// A removable chip (`owner/repo`, a muted chat).
fn removable_chip<L, D, P>(
    test_id: &str,
    remove_id: &str,
    label: L,
    disabled: D,
    on_remove: P,
) -> impl IntoElement + use<L, D, P>
where
    L: IntoReactive<SharedString>,
    D: Fn() -> bool + 'static,
    P: Fn() + 'static,
{
    view()
        .test_id(test_id)
        .flex_row()
        .items_center()
        .gap_0p5()
        .pl_2p5()
        .rounded_full()
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::muted_bg)
        .child(text(label).text_xs().number_of_lines(1).text_color(ui::fg))
        .child(quiet_button(remove_id, "×", || false, disabled, on_remove))
}

// ---------------------------------------------------------------- 飞书与分拣

fn chat_type_label(kind: &str) -> &'static str {
    if kind == "p2p" { "私聊" } else { "群聊" }
}

fn chat_display_name(chat: &KnownFeishuChatView) -> String {
    let name = chat.name.trim();
    if name.is_empty() || is_internal_id(name) {
        "未命名会话".to_owned()
    } else {
        redact_ids(name)
    }
}

fn chat_slug(chat: &KnownFeishuChatView) -> String {
    if !is_internal_id(&chat.key) {
        name_slug(&chat.key)
    } else if !is_internal_id(&chat.name) && !chat.name.trim().is_empty() {
        name_slug(&chat.name)
    } else {
        format!("hidden-{}", short_hash(&chat.key))
    }
}

fn mute_entry_slug(entry: &str) -> String {
    if is_internal_id(entry) {
        format!("hidden-{}", short_hash(entry))
    } else {
        name_slug(entry)
    }
}

fn mute_entry_label(entry: &str, known: &[KnownFeishuChatView]) -> String {
    if let Some(chat) = known.iter().find(|c| c.key == entry || c.name == entry) {
        return chat_display_name(chat);
    }
    if is_internal_id(entry) {
        "未识别的会话（编号已隐藏）".to_owned()
    } else {
        entry.to_owned()
    }
}

/// The mute list minus every entry naming `chat` (its key or its name).
fn mute_list_without(list: &[String], chat: &KnownFeishuChatView) -> Vec<String> {
    list.iter()
        .filter(|m| **m != chat.key && **m != chat.name)
        .cloned()
        .collect()
}

fn mute_list_with(list: &[String], entry: &str) -> Vec<String> {
    let mut next = list.to_vec();
    if !next.iter().any(|m| m == entry) {
        next.push(entry.to_owned());
    }
    next
}

fn current_mute_list(store: AppStore) -> Vec<String> {
    store.read_untracked(|app| {
        app.hub_settings
            .as_ref()
            .map(|h| h.feishu.mute_chats.clone())
            .unwrap_or_default()
    })
}

fn save_mute_list(store: AppStore, list: Vec<String>) {
    save_hub(
        store,
        HubSettingsPatch {
            feishu_mute_chats: Some(list),
            ..HubSettingsPatch::default()
        },
    );
}

fn observer_failing(s: &FeishuObserverStatusView) -> bool {
    s.uat_expired || !s.ok || s.error.is_some()
}

fn observer_dot(f: &FeishuSettingsView) -> AdaptiveColor {
    match &f.observer_status {
        _ if !f.observer_available => ui::status_pending_color(),
        None => ui::status_pending_color(),
        Some(s) if observer_failing(s) => ui::status_danger_color(),
        Some(_) => ui::status_online_color(),
    }
}

fn observer_headline(f: &FeishuSettingsView) -> String {
    if !f.observer_available {
        return "飞书观察暂不可用".to_owned();
    }
    match &f.observer_status {
        None => "观察者还没有运行过".to_owned(),
        Some(s) if s.uat_expired => "飞书授权已过期，观察已暂停".to_owned(),
        Some(s) if observer_failing(s) => {
            if s.consecutive_failures > 1 {
                format!("最近同步失败（已连续 {} 次）", s.consecutive_failures)
            } else {
                "最近一次同步失败".to_owned()
            }
        }
        Some(_) if !f.observe_groups && !f.observe_dm => "观察者正常，群聊与私聊观察都已关闭".to_owned(),
        Some(_) => "观察者运行正常".to_owned(),
    }
}

fn observer_meta(s: &FeishuObserverStatusView, now: i64, offset: i32) -> String {
    let mut parts = Vec::new();
    parts.push(match s.last_run_at {
        Some(ts) => format!("上次 {}（{}）", format_clock(ts, offset), format_ago(now, ts)),
        None => "尚未运行".to_owned(),
    });
    if observer_failing(s)
        && let Some(ok) = s.last_ok_at
    {
        parts.push(format!("上次成功 {}", format_clock(ok, offset)));
    }
    parts.push(format!(
        "拉取 {} · 新增 {} · 补全群名 {}",
        s.fetched, s.inserted, s.enriched_chats
    ));
    parts.join(" · ")
}

fn feishu_section(store: AppStore) -> impl IntoElement {
    view()
        .test_id("settings-feishu")
        .gap_6()
        .child(
            view()
                .gap_3()
                .child(observer_card(store))
                .child(hub_settings_notices(store)),
        )
        .child(when(
            move || store.read(|app| app.hub_settings.is_some()),
            move || feishu_controls(store),
        ))
}

fn observer_card(store: AppStore) -> impl IntoElement {
    let feishu = computed(move || {
        store.read(|app| app.hub_settings.as_ref().map(|h| h.feishu.clone()))
    });
    let status = move |f: fn(&FeishuObserverStatusView) -> bool| {
        feishu.with(|fs| {
            fs.as_ref()
                .and_then(|fs| fs.observer_status.as_ref())
                .is_some_and(f)
        })
    };
    view()
        .gap_2()
        .child(
            view()
                .test_id("feishu-observer-status")
                .flex_row()
                .items_center()
                .gap_3()
                .px_4()
                .py_3()
                .rounded(px(12.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(status_dot(move || {
                    feishu.with(|f| f.as_ref().map_or_else(ui::status_pending_color, observer_dot))
                }))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_0p5()
                        .child(view().test_id("feishu-observer-headline").child(
                            text(move || {
                                feishu.with(|f| {
                                    SharedString::from(f.as_ref().map_or_else(
                                        || "还没有读取到飞书观察状态".to_owned(),
                                        observer_headline,
                                    ))
                                })
                            })
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::fg),
                        ))
                        .child(view().test_id("feishu-observer-meta").child(
                            text(move || {
                                let offset = store.read(|app| app.timeline_utc_offset_minutes);
                                let now = nsh_core::time::unix_ms() as i64;
                                feishu.with(|f| {
                                    SharedString::from(
                                        f.as_ref()
                                            .and_then(|f| f.observer_status.as_ref())
                                            .map_or_else(
                                                || "暂无同步记录".to_owned(),
                                                |s| observer_meta(s, now, offset),
                                            ),
                                    )
                                })
                            })
                            .text_xs()
                            .tabular_nums()
                            .number_of_lines(2)
                            .text_color(ui::muted_fg),
                        )),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .flex_shrink_0()
                        .child(hub_saving_pill(store))
                        .child(quiet_button(
                            "feishu-refresh-btn",
                            "刷新",
                            || false,
                            move || {
                                store.read(|app| {
                                    app.hub_settings_loading
                                        || !app.session.connection.state().is_connected()
                                })
                            },
                            move || store.refresh_hub_settings(),
                        )),
                ),
        )
        .child(when(
            move || status(|s| s.uat_expired),
            || {
                notice_banner(
                    "feishu-uat-expired",
                    "飞书用户授权已过期，消息观察已暂停。请在主端重新完成飞书登录授权，然后点「刷新」。",
                )
            },
        ))
        .child(when(
            move || status(|s| !s.uat_expired && s.error.is_some()),
            move || {
                notice_banner("feishu-observer-error", move || {
                    feishu.with(|f| {
                        let err = f
                            .as_ref()
                            .and_then(|f| f.observer_status.as_ref())
                            .and_then(|s| s.error.as_deref())
                            .unwrap_or("");
                        SharedString::from(format!(
                            "最近一次同步出错：{}",
                            calm_error(&redact_ids(err))
                        ))
                    })
                })
            },
        ))
        .child(when(
            move || feishu.with(|f| f.as_ref().is_some_and(|f| !f.observer_available)),
            || {
                calm_banner(
                    "feishu-observer-unavailable",
                    "主端还没有配置飞书，或找不到 lark-cli，观察暂不可用；下面的设置会先保存，配好后自动生效。",
                )
            },
        ))
        .child(when(
            move || feishu.with(|f| f.as_ref().is_some_and(|f| f.shadow_mode)),
            || {
                calm_banner(
                    "feishu-shadow-mode",
                    "飞书渠道处于演练模式：不连长连接、不发消息，观察结果只作预览。",
                )
            },
        ))
}

fn feishu_controls(store: AppStore) -> impl IntoElement {
    view()
        .gap_6()
        .child(settings_group(
            "settings-group-feishu-observe",
            "消息观察",
            vec![
                settings_row(
                    "feishu-row-observe-groups",
                    "群聊观察",
                    "把你所在群聊的新消息同步进时间线，供分拣与日报参考",
                    toggle_switch(
                        "feishu-observe-groups-toggle",
                        "群聊观察",
                        move || hub_read(store, |h| h.feishu.observe_groups).unwrap_or(false),
                        move |on| {
                            save_hub(
                                store,
                                HubSettingsPatch {
                                    feishu_observe: Some(on),
                                    ..HubSettingsPatch::default()
                                },
                            );
                        },
                    ),
                ),
                settings_row(
                    "feishu-row-observe-dm",
                    "他人 1v1 私聊观察",
                    "默认关闭；你与机器人的私聊始终自动排除，不会形成回环",
                    toggle_switch(
                        "feishu-observe-dm-toggle",
                        "他人 1v1 私聊观察",
                        move || hub_read(store, |h| h.feishu.observe_dm).unwrap_or(false),
                        move |on| {
                            save_hub(
                                store,
                                HubSettingsPatch {
                                    feishu_dm: Some(on),
                                    ..HubSettingsPatch::default()
                                },
                            );
                        },
                    ),
                ),
                settings_row(
                    "feishu-row-interval",
                    "轮询间隔",
                    "多久向飞书拉取一次新消息",
                    choice_control(
                        "feishu-interval",
                        FEISHU_INTERVAL_CHOICES,
                        move || hub_read(store, |h| h.feishu.observer_interval_s),
                        move |v| {
                            save_hub(
                                store,
                                HubSettingsPatch {
                                    feishu_observer_interval_s: Some(v),
                                    ..HubSettingsPatch::default()
                                },
                            );
                        },
                    ),
                ),
            ],
        ))
        .child(mute_card(store))
        .child(bot_group(store))
        .child(settings_group(
            "settings-group-triage",
            "语义分拣（Triage）",
            vec![
                settings_row(
                    "triage-row-enabled",
                    "启用语义分拣",
                    "把新到的消息与邮件按事项归类，挑出需要你处理的",
                    toggle_switch(
                        "triage-enabled-toggle",
                        "启用语义分拣",
                        move || hub_read(store, |h| h.triage.enabled).unwrap_or(false),
                        move |on| {
                            save_hub(
                                store,
                                HubSettingsPatch {
                                    triage_enabled: Some(on),
                                    ..HubSettingsPatch::default()
                                },
                            );
                        },
                    ),
                ),
                settings_row(
                    "triage-row-interval",
                    "分拣周期",
                    "多久检查一次待分拣的新内容",
                    choice_control(
                        "triage-interval",
                        TRIAGE_INTERVAL_CHOICES,
                        move || hub_read(store, |h| h.triage.interval_s),
                        move |v| {
                            save_hub(
                                store,
                                HubSettingsPatch {
                                    triage_interval_s: Some(v),
                                    ..HubSettingsPatch::default()
                                },
                            );
                        },
                    ),
                ),
                settings_row(
                    "triage-row-batch",
                    "单批条数",
                    "每轮最多分拣多少条；越大越省调用，单轮越慢",
                    choice_control(
                        "triage-batch",
                        TRIAGE_BATCH_CHOICES,
                        move || hub_read(store, |h| u64::from(h.triage.batch)),
                        move |v| {
                            save_hub(
                                store,
                                HubSettingsPatch {
                                    triage_batch: u32::try_from(v).ok(),
                                    ..HubSettingsPatch::default()
                                },
                            );
                        },
                    ),
                ),
            ],
        ))
}

fn mute_card(store: AppStore) -> impl IntoElement {
    let chats = computed(move || {
        store.read(|app| {
            app.hub_settings
                .as_ref()
                .map(|h| h.feishu.known_chats.clone())
                .unwrap_or_default()
        })
    });
    let muted = computed(move || {
        store.read(|app| {
            app.hub_settings
                .as_ref()
                .map(|h| h.feishu.mute_chats.clone())
                .unwrap_or_default()
        })
    });
    let draft = signal(String::new());
    let add = move || {
        let entry = draft.get_untracked().trim().to_owned();
        if entry.is_empty() {
            return;
        }
        draft.set(String::new());
        let list = current_mute_list(store);
        if !list.contains(&entry) {
            save_mute_list(store, mute_list_with(&list, &entry));
        }
    };
    titled_card(
        "feishu-mute-card",
        "静音群聊（一键静音 / 取消静音）",
        view()
            .child(each(
                chats,
                |c: &KnownFeishuChatView| c.key.clone(),
                move |chat, _| known_chat_row(store, chat),
            ))
            .child(when(
                move || chats.with(Vec::is_empty),
                || {
                    view()
                        .test_id("feishu-chats-empty")
                        .border_t_1()
                        .border_color(ui::border_color)
                        .px_4()
                        .py_3()
                        .child(
                            text("近期还没有观察到会话；也可以直接在下面按群名添加静音。")
                                .text_xs()
                                .text_color(ui::muted_fg),
                        )
                },
            ))
            .child(
                view()
                    .border_t_1()
                    .border_color(ui::border_color)
                    .px_4()
                    .py_3()
                    .gap_2()
                    .child(
                        text("已静音的会话不进时间线，也不参与分拣")
                            .text_xs()
                            .text_color(ui::muted_fg),
                    )
                    .child(
                        view()
                            .test_id("feishu-mute-chips")
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(each(
                                muted,
                                |m: &String| m.clone(),
                                move |entry, _| mute_chip(store, entry),
                            ))
                            .child(when(
                                move || muted.with(Vec::is_empty),
                                || {
                                    text("暂无静音会话")
                                        .test_id("feishu-mute-empty")
                                        .text_xs()
                                        .text_color(ui::muted_fg)
                                },
                            )),
                    )
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(inline_input(
                                260.0,
                                ime_input_field(
                                    "feishu-mute-input",
                                    "输入群名后添加静音",
                                    || false,
                                    move || draft.get(),
                                    move |v| draft.set(v.to_owned()),
                                    move |_| add(),
                                ),
                            ))
                            .child(action_button(
                                "feishu-mute-add-btn",
                                "添加",
                                false,
                                move || {
                                    draft.with(|d| d.trim().is_empty())
                                        || store.read(|app| {
                                            app.hub_settings_saving || app.is_unpaired()
                                        })
                                },
                                add,
                            )),
                    ),
            ),
    )
}

fn known_chat_row(store: AppStore, chat: ReadSignal<KnownFeishuChatView>) -> impl IntoElement {
    // Rows are keyed by the chat's key, which never changes for the row, so its id slug is fixed.
    let slug = chat.with_untracked(chat_slug);
    let muted = move || chat.with(|c| c.muted);
    view()
        .test_id(&format!("feishu-chat-{slug}"))
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .py_2p5()
        .border_t_1()
        .border_color(ui::border_color)
        .child(status_dot(move || {
            if muted() {
                ui::status_pending_color()
            } else {
                ui::status_online_color()
            }
        }))
        .child(
            text(move || chat.with(|c| SharedString::from(chat_display_name(c))))
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .number_of_lines(1)
                .text_color(ui::fg),
        )
        .child(pill_badge(
            move || chat.with(|c| SharedString::from(chat_type_label(&c.chat_type))),
            false,
        ))
        .child(when(muted, || pill_badge("已静音", false)))
        .child(action_button(
            &format!("feishu-chat-toggle-{slug}"),
            move || SharedString::from(if muted() { "取消静音" } else { "静音" }),
            false,
            move || store.read(|app| app.hub_settings_saving || app.is_unpaired()),
            move || {
                let current = chat.with_untracked(Clone::clone);
                let list = current_mute_list(store);
                let next = if current.muted {
                    mute_list_without(&list, &current)
                } else {
                    mute_list_with(&list, &current.key)
                };
                save_mute_list(store, next);
            },
        ))
}

fn mute_chip(store: AppStore, entry: ReadSignal<String>) -> impl IntoElement {
    // Rows are keyed by the entry itself, so its slug never changes.
    let slug = entry.with_untracked(|e| mute_entry_slug(e));
    removable_chip(
        &format!("feishu-mute-chip-{slug}"),
        &format!("feishu-mute-remove-{slug}"),
        move || {
            let e = entry.get();
            store.read(|app| {
                SharedString::from(mute_entry_label(
                    &e,
                    app.hub_settings
                        .as_ref()
                        .map_or(&[][..], |h| h.feishu.known_chats.as_slice()),
                ))
            })
        },
        move || store.read(|app| app.hub_settings_saving || app.is_unpaired()),
        move || {
            let e = entry.with_untracked(Clone::clone);
            let list = current_mute_list(store);
            save_mute_list(store, list.into_iter().filter(|m| *m != e).collect());
        },
    )
}

fn bot_group(store: AppStore) -> impl IntoElement {
    // `None` = untouched: the input shows the hub's value until the user types.
    let ack_draft: Signal<Option<String>> = signal(None);
    let done_draft: Signal<Option<String>> = signal(None);
    let last_submitted: Signal<Option<(String, String)>> = signal(None);
    let current_ack = move || hub_read(store, |h| h.feishu.ack_emoji.clone()).unwrap_or_default();
    let current_done = move || {
        hub_read(store, |h| h.feishu.ack_done_emoji.clone().unwrap_or_default()).unwrap_or_default()
    };
    effect(move || {
        let live = (current_ack(), current_done());
        let matched = last_submitted.with(|s| s.as_ref().is_some_and(|v| *v == live));
        if matched {
            ack_draft.set(None);
            done_draft.set(None);
            last_submitted.set(None);
        }
    });
    let ack_value = move || ack_draft.get().unwrap_or_else(current_ack);
    let done_value = move || done_draft.get().unwrap_or_else(current_done);
    let dirty =
        move || ack_value().trim() != current_ack() || done_value().trim() != current_done();
    let save = move || {
        if store.read_untracked(|app| app.hub_settings_saving || app.is_unpaired()) {
            return;
        }
        let ack = ack_value().trim().to_owned();
        let done = done_value().trim().to_owned();
        if ack.is_empty() {
            return;
        }
        let mut patch = HubSettingsPatch::default();
        if ack != current_ack() {
            patch.feishu_ack_emoji = Some(ack.clone());
        }
        if done != current_done() {
            // `Some("")` clears the done emoji on the hub.
            patch.feishu_ack_done_emoji = Some(done.clone());
        }
        if patch == HubSettingsPatch::default() {
            return;
        }
        last_submitted.set(Some((ack, done)));
        save_hub(store, patch);
    };
    settings_group(
        "settings-group-feishu-bot",
        "机器人交互",
        vec![
            settings_row(
                "feishu-row-stream",
                "流式卡片回复",
                "机器人边想边写，用一张持续更新的卡片回复",
                toggle_switch(
                    "feishu-stream-toggle",
                    "流式卡片回复",
                    move || hub_read(store, |h| h.feishu.stream_replies).unwrap_or(false),
                    move |on| {
                        save_hub(
                            store,
                            HubSettingsPatch {
                                feishu_stream_replies: Some(on),
                                ..HubSettingsPatch::default()
                            },
                        );
                    },
                ),
            ),
            settings_row(
                "feishu-row-ack",
                "处理中表情反馈",
                "收到消息后先贴一个表情，让对方知道已经在处理",
                toggle_switch(
                    "feishu-ack-toggle",
                    "处理中表情反馈",
                    move || hub_read(store, |h| h.feishu.ack_reaction_enabled).unwrap_or(false),
                    move |on| {
                        save_hub(
                            store,
                            HubSettingsPatch {
                                feishu_ack_reaction_enabled: Some(on),
                                ..HubSettingsPatch::default()
                            },
                        );
                    },
                ),
            ),
            settings_row(
                "feishu-row-ack-emoji",
                "表情样式",
                "处理中与完成时贴的飞书表情代码，如 OnIt、DONE；完成表情留空即不贴",
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(inline_input(
                        96.0,
                        ime_input_field(
                            "feishu-ack-emoji-input",
                            "OnIt",
                            || false,
                            ack_value,
                            move |v| ack_draft.set(Some(v.to_owned())),
                            move |_| save(),
                        ),
                    ))
                    .child(inline_input(
                        112.0,
                        ime_input_field(
                            "feishu-done-emoji-input",
                            "完成（可空）",
                            || false,
                            done_value,
                            move |v| done_draft.set(Some(v.to_owned())),
                            move |_| save(),
                        ),
                    ))
                    .child(action_button(
                        "feishu-ack-save-btn",
                        "保存表情",
                        false,
                        move || {
                            !dirty()
                                || ack_value().trim().is_empty()
                                || store.read(|app| app.hub_settings_saving || app.is_unpaired())
                        },
                        save,
                    )),
            ),
        ],
    )
}

// ---------------------------------------------------------------- 定时任务

fn lane_label(lane: &str) -> String {
    match lane {
        "console:main" => "主对话".to_owned(),
        other => other
            .strip_prefix("task:")
            .map_or_else(|| other.to_owned(), |t| format!("任务线程 {t}")),
    }
}

fn job_times(job: &ScheduledJobView, now: i64, offset: i32) -> String {
    let today = local_day(now, offset);
    let next = if !job.enabled {
        "已暂停".to_owned()
    } else {
        job.next_run_at.map_or_else(
            || "下次时间待定".to_owned(),
            |ts| format!("下次 {}", format_when(ts, offset, today)),
        )
    };
    let last = job.last_run_at.map_or_else(
        || "还没有运行过".to_owned(),
        |ts| format!("上次 {}", format_when(ts, offset, today)),
    );
    format!("{next} · {last}")
}

fn jobs_section(store: AppStore) -> impl IntoElement {
    let jobs = computed(move || {
        store.read(|app| {
            app.hub_settings
                .as_ref()
                .map(|h| h.jobs.clone())
                .unwrap_or_default()
        })
    });
    let loaded = move || store.read(|app| app.hub_settings.is_some());
    view()
        .test_id("settings-jobs")
        .gap_4()
        .child(summary_bar(
            "jobs-summary",
            move || {
                jobs.with(|j| {
                    let on = j.iter().filter(|j| j.enabled).count();
                    SharedString::from(if j.is_empty() {
                        "主端定时任务".to_owned()
                    } else {
                        format!("共 {} 个定时任务 · 已启用 {on} 个", j.len())
                    })
                })
            },
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(hub_saving_pill(store))
                .child(quiet_button(
                    "jobs-refresh-btn",
                    "刷新",
                    || false,
                    move || {
                        store.read(|app| {
                            app.hub_settings_loading
                                || !app.session.connection.state().is_connected()
                        })
                    },
                    move || store.refresh_hub_settings(),
                )),
        ))
        .child(hub_settings_notices(store))
        .child(when(
            move || loaded() && jobs.with(Vec::is_empty),
            || {
                view()
                    .test_id("jobs-empty")
                    .p_6()
                    .gap_1()
                    .items_center()
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(ui::border_color)
                    .child(
                        text("还没有定时任务")
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::fg),
                    )
                    .child(
                        text("在主端数据目录的 config/jobs.yaml 里加上早报、周复盘等任务，保存后会出现在这里。")
                            .text_xs()
                            .text_color(ui::muted_fg),
                    )
            },
        ))
        .child(when(
            move || jobs.with(|j| !j.is_empty()),
            move || {
                list_card(
                    "jobs-list",
                    each(
                        jobs,
                        |j: &ScheduledJobView| j.name.clone(),
                        move |job, _| job_row(store, job),
                    ),
                )
            },
        ))
}

fn job_row(store: AppStore, job: ReadSignal<ScheduledJobView>) -> impl IntoElement {
    // Rows are keyed by job name, which never changes for the row.
    let slug = job.with_untracked(|j| sanitize_id(&j.name));
    let running = move || store.read(|app| job.with(|j| app.job_running.contains(&j.name)));
    view()
        .test_id(&format!("job-row-{slug}"))
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .border_t_1()
        .border_color(ui::border_color)
        .child(status_dot(move || {
            job.with(|j| {
                if j.last_error.is_some() {
                    ui::status_danger_color()
                } else if j.enabled {
                    ui::status_online_color()
                } else {
                    ui::status_pending_color()
                }
            })
        }))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text(move || job.with(|j| SharedString::from(j.name.clone())))
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .font_family("ui-monospace")
                                .number_of_lines(1)
                                .text_color(ui::fg),
                        )
                        .child(pill_badge(
                            move || job.with(|j| SharedString::from(j.schedule_label.clone())),
                            false,
                        )),
                )
                .child(
                    text(move || {
                        job.with(|j| {
                            SharedString::from(format!(
                                "执行 {} · 写入 {}",
                                j.action,
                                lane_label(&j.lane)
                            ))
                        })
                    })
                    .text_xs()
                    .number_of_lines(1)
                    .text_color(ui::muted_fg),
                )
                .child(view().test_id(&format!("job-times-{slug}")).child(
                    text(move || {
                        let offset = store.read(|app| app.timeline_utc_offset_minutes);
                        let now = nsh_core::time::unix_ms() as i64;
                        job.with(|j| SharedString::from(job_times(j, now, offset)))
                    })
                    .text_xs()
                    .tabular_nums()
                    .number_of_lines(1)
                    .text_color(ui::muted_fg),
                ))
                .child(when(
                    move || job.with(|j| j.last_error.is_some()),
                    {
                        let slug = slug.clone();
                        move || {
                            view()
                                .test_id(&format!("job-error-{slug}"))
                                .flex_row()
                                .child(
                                    view()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(ui::status_danger_soft)
                                        .child(
                                            text(move || {
                                                job.with(|j| {
                                                    SharedString::from(format!(
                                                        "上次出错：{}",
                                                        calm_error(&redact_ids(
                                                            j.last_error.as_deref().unwrap_or("")
                                                        ))
                                                    ))
                                                })
                                            })
                                            .text_xs()
                                            .number_of_lines(1)
                                            .text_color(ui::status_danger_color),
                                        ),
                                )
                        }
                    },
                )),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                .child(action_button(
                    &format!("job-run-{slug}"),
                    move || SharedString::from(if running() { "触发中…" } else { "立即运行" }),
                    false,
                    move || running() || store.read(|app| app.is_unpaired()),
                    move || store.run_scheduled_job_now(job.with_untracked(|j| j.name.clone())),
                ))
                .child(toggle_switch(
                    &format!("job-toggle-{slug}"),
                    "启用定时任务",
                    move || job.with(|j| j.enabled),
                    move |on| {
                        store.toggle_scheduled_job(job.with_untracked(|j| j.name.clone()), on);
                    },
                )),
        )
}

// ---------------------------------------------------------------- 已归档

fn archived_section(store: AppStore) -> impl IntoElement {
    let projects = computed(move || {
        store.read(|app| {
            app.archived_projects
                .iter()
                .map(|p| {
                    let sub = p
                        .summary
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| p.group.clone())
                        .unwrap_or_else(|| "已归档的项目".to_owned());
                    (p.id.clone(), p.name.clone(), sub)
                })
                .collect::<Vec<_>>()
        })
    });
    let threads = computed(move || {
        store.read(|app| {
            let offset = app.timeline_utc_offset_minutes;
            let now = nsh_core::time::unix_ms() as i64;
            let today = local_day(now, offset);
            app.all_archived_threads()
                .into_iter()
                .map(|t| {
                    let title = t
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&t.id.0)
                        .to_owned();
                    let project = t
                        .project_id
                        .as_ref()
                        .and_then(|pid| app.session.store.projects.get(pid))
                        .map_or_else(|| "主对话".to_owned(), |p| p.name.clone());
                    let ts = t.last_item_at.unwrap_or(t.created_at);
                    let when = format!(
                        "{} {}",
                        format_day_label(local_day(ts, offset), today),
                        format_clock(ts, offset)
                    );
                    (t.id.clone(), title, format!("{project} · 最近活动 {when}"))
                })
                .collect::<Vec<_>>()
        })
    });
    view()
        .test_id("settings-archived")
        .gap_6()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_end()
                .child(quiet_button(
                    "archived-refresh-btn",
                    "刷新",
                    || false,
                    move || {
                        store.read(|app| {
                            app.archived_loading
                                || !app.session.connection.state().is_connected()
                        })
                    },
                    move || store.refresh_archived_items(),
                )),
        )
        .child(
            view()
                .gap_2()
                .child(archived_heading("已归档项目", move || {
                    projects.with(Vec::len)
                }))
                .child(when(
                    move || projects.with(Vec::is_empty),
                    || archived_empty("archived-projects-empty", "暂无已归档项目"),
                ))
                .child(when(
                    move || projects.with(|p| !p.is_empty()),
                    move || {
                        list_card(
                            "archived-projects",
                            each(
                                projects,
                                |(id, ..): &(ProjectId, String, String)| id.0.clone(),
                                move |row, _| {
                                    let id = row.with_untracked(|(id, ..)| id.clone());
                                    archived_row(
                                        &format!("archived-project-{}", sanitize_id(&id.0)),
                                        move || row.with(|(_, name, _)| SharedString::from(name.clone())),
                                        move || row.with(|(_, _, sub)| SharedString::from(sub.clone())),
                                        &format!("archived-project-restore-{}", sanitize_id(&id.0)),
                                        "恢复到侧栏",
                                        move || store.archive_project(id.clone(), false),
                                    )
                                },
                            ),
                        )
                    },
                )),
        )
        .child(
            view()
                .gap_2()
                .child(archived_heading("已归档线程", move || {
                    threads.with(Vec::len)
                }))
                .child(when(
                    move || threads.with(Vec::is_empty),
                    || archived_empty("archived-threads-empty", "暂无已归档线程"),
                ))
                .child(when(
                    move || threads.with(|t| !t.is_empty()),
                    move || {
                        list_card(
                            "archived-threads",
                            each(
                                threads,
                                |(id, ..): &(LaneId, String, String)| id.0.clone(),
                                move |row, _| {
                                    let lane = row.with_untracked(|(id, ..)| id.clone());
                                    archived_row(
                                        &format!("archived-thread-{}", sanitize_id(&lane.0)),
                                        move || row.with(|(_, title, _)| SharedString::from(title.clone())),
                                        move || row.with(|(_, _, sub)| SharedString::from(sub.clone())),
                                        &format!(
                                            "archived-thread-restore-{}",
                                            sanitize_id(&lane.0)
                                        ),
                                        "恢复线程",
                                        move || store.set_thread_archived(lane.clone(), false),
                                    )
                                },
                            ),
                        )
                    },
                )),
        )
}

fn archived_heading(label: &'static str, count: impl Fn() -> usize + 'static) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .px_1()
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::muted_fg),
        )
        .child(
            text(move || SharedString::from(count().to_string()))
                .text_xs()
                .tabular_nums()
                .text_color(ui::muted_fg),
        )
}

fn archived_empty(test_id: &str, label: &'static str) -> impl IntoElement + use<> {
    view()
        .test_id(test_id)
        .px_4()
        .py_4()
        .rounded(px(12.0))
        .border_1()
        .border_color(ui::border_color)
        .child(text(label).text_xs().text_color(ui::muted_fg))
}

fn archived_row<T, S, F>(
    test_id: &str,
    title: T,
    subtitle: S,
    button_id: &str,
    button_label: &'static str,
    on_restore: F,
) -> impl IntoElement + use<T, S, F>
where
    T: IntoReactive<SharedString> + 'static,
    S: IntoReactive<SharedString> + 'static,
    F: Fn() + 'static,
{
    view()
        .test_id(test_id)
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .border_t_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(title)
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .number_of_lines(1)
                        .text_color(ui::fg),
                )
                .child(
                    text(subtitle)
                        .text_xs()
                        .number_of_lines(1)
                        .text_color(ui::muted_fg),
                ),
        )
        .child(action_button(
            button_id,
            button_label,
            false,
            || false,
            on_restore,
        ))
}

// ---------------------------------------------------------------- 诊断与关于

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{} KB", bytes / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    if days > 0 {
        format!("{days} 天 {hours} 小时")
    } else if hours > 0 {
        format!("{hours} 小时 {mins} 分")
    } else {
        format!("{mins} 分钟")
    }
}

/// `(title, value)` rows of the diagnostics card; empty before the hub answers.
fn diagnostics_rows(app: &ut_client::app_state::DesktopAppState) -> Vec<(&'static str, String)> {
    let mut rows = vec![("连接状态", app.connection_status_label())];
    let Some(d) = &app.hub_diagnostics else {
        return rows;
    };
    rows.push((
        "主端版本",
        format!(
            "v{} · 协议 v{} · 数据结构 v{}",
            d.hub_version, d.protocol_version, d.schema_version
        ),
    ));
    rows.push(("运行时长", format_uptime(d.uptime_secs)));
    rows.push((
        "当前时区",
        if d.active_tz.is_empty() {
            "未报告".to_owned()
        } else {
            d.active_tz.clone()
        },
    ));
    rows.push((
        "数据目录",
        d.home_display
            .clone()
            .unwrap_or_else(|| "未报告".to_owned()),
    ));
    rows.push(("数据库 ut.db", format_bytes(d.db_size_bytes)));
    rows.push((
        "知识库 ut-kb.sqlite",
        format!(
            "{} · {}",
            format_bytes(d.kb_size_bytes),
            format_kb_engine(&d.kb_engine)
        ),
    ));
    rows.push(("飞书连接", d.feishu_state.clone()));
    rows.push(("中继连接", d.relay_state.clone()));
    rows.push((
        "外部数据源",
        format!(
            "{} 个已启用 · {} 项异常",
            d.sources_enabled, d.sources_failing
        ),
    ));
    rows
}

fn local_update_card(store: AppStore) -> impl IntoElement {
    let commits = computed(move || {
        store.read(|app| {
            app.local_update
                .as_ref()
                .map(|u| u.commits.iter().take(6).cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let phase_memo = computed(move || {
        store.read(|app| {
            let running = app.running_desktop_commit();
            app.local_update
                .as_ref()
                .map(|u| u.effective_phase(running))
                .unwrap_or(LocalUpdatePhase::UpToDate)
        })
    });
    let comp_summary = computed(move || {
        store.read(|app| {
            let running = app.running_desktop_commit();
            let Some(u) = &app.local_update else {
                return String::new();
            };
            let order = ["ut-app", "ut-hub", "ut-node", "ut"];
            let mut parts = Vec::new();
            for key in order {
                let sha = if key == "ut-app" && is_concrete_sha(running) {
                    Some(running)
                } else {
                    u.installed_components.get(key).map(String::as_str)
                };
                if let Some(s) = sha.filter(|s| !s.trim().is_empty()) {
                    let pending_mark = if u.pending_components.iter().any(|p| p == key)
                        || (key == "ut-app" && u.running_app_lags_installed(running))
                    {
                        " (待更新)"
                    } else {
                        ""
                    };
                    parts.push(format!("{} {}{}", component_label(key), short_sha(s), pending_mark));
                }
            }
            parts.join(" · ")
        })
    });

    view()
        .test_id("settings-local-update-card")
        .gap_3()
        .px_4()
        .py_4()
        .rounded(px(12.0))
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        // Header + Check / Apply buttons
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_0p5()
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(status_dot(move || match phase_memo.get() {
                                    LocalUpdatePhase::Ready | LocalUpdatePhase::UpToDate => {
                                        ui::status_online_color()
                                    }
                                    LocalUpdatePhase::Failed => ui::status_danger_color(),
                                    _ => ui::status_pending_color(),
                                }))
                                .child(
                                    text("基于 main 自动更新")
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ui::fg),
                                ),
                        )
                        .child(
                            text(move || {
                                store.read(|app| {
                                    if !app.local_update_available {
                                        return SharedString::from(
                                            "当前设备未配置本机源码自动更新（可运行 scripts/local-main-updater.sh --install-launchagent 启用）",
                                        );
                                    }
                                    let running = app.running_desktop_commit();
                                    SharedString::from(
                                        app.local_update
                                            .as_ref()
                                            .map(|u| {
                                                let headline = u.sidebar_headline(running);
                                                let sub = u.sidebar_subline(running);
                                                if sub.is_empty() {
                                                    headline
                                                } else {
                                                    format!("{headline} · {sub}")
                                                }
                                            })
                                            .unwrap_or_else(|| "已接入本机更新器，点「检查更新」同步 origin/main".to_owned()),
                                    )
                                })
                            })
                            .test_id("settings-update-status")
                            .text_xs()
                            .text_color(ui::muted_fg),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(quiet_button(
                            "settings-update-check-btn",
                            "检查更新",
                            || false,
                            move || {
                                store.read(|app| !app.local_update_available)
                                    || phase_memo.get().is_busy()
                            },
                            move || store.check_local_updates(),
                        ))
                        .child(when(
                            move || {
                                store.read(|app| app.local_update_available)
                                    && matches!(
                                        phase_memo.get(),
                                        LocalUpdatePhase::Available
                                            | LocalUpdatePhase::Ready
                                            | LocalUpdatePhase::WaitingIdle
                                            | LocalUpdatePhase::Failed
                                    )
                            },
                            move || {
                                action_button(
                                    "settings-update-apply-btn",
                                    move || {
                                        SharedString::from(match phase_memo.get() {
                                            LocalUpdatePhase::Ready => "重启以应用更新",
                                            LocalUpdatePhase::WaitingIdle => "强制立即更新",
                                            LocalUpdatePhase::Failed => "重试更新",
                                            _ => "立即更新",
                                        })
                                    },
                                    true,
                                    move || phase_memo.get().is_busy(),
                                    move || match phase_memo.get_untracked() {
                                        LocalUpdatePhase::Ready => {
                                            store.apply_local_update(false, false);
                                        }
                                        LocalUpdatePhase::WaitingIdle => {
                                            store.apply_local_update(true, false);
                                        }
                                        _ => store.sync_local_updates(),
                                    },
                                )
                            },
                        )),
                ),
        )
        // Per-component commit summary
        .child(when(
            move || comp_summary.with(|s| !s.is_empty()),
            move || {
                text(move || comp_summary.with(|s| SharedString::from(s.clone())))
                    .test_id("settings-update-components")
                    .text_xs()
                    .tabular_nums()
                    .text_color(ui::muted_fg)
            },
        ))
        // Commit changelog when behind
        .child(when(
            move || commits.with(|c| !c.is_empty()),
            move || {
                view()
                    .test_id("settings-update-commits")
                    .gap_1()
                    .p_2p5()
                    .rounded(px(ui::tokens::CORNER_ITEM))
                    .bg(ui::surface_bg)
                    .border_1()
                    .border_color(ui::border_color)
                    .child(each(
                        commits,
                        |c: &LocalUpdateCommit| c.sha.clone(),
                        |c, _| {
                            view()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(
                                    text(move || {
                                        c.with(|item| SharedString::from(item.short_sha.clone()))
                                    })
                                    .text_xs()
                                    .tabular_nums()
                                    .text_color(ui::muted_fg),
                                )
                                .child(
                                    text(move || {
                                        c.with(|item| SharedString::from(item.subject.clone()))
                                    })
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_xs()
                                    .number_of_lines(1)
                                    .text_color(ui::fg),
                                )
                        },
                    ))
            },
        ))
        // Update policy selector (T3 Code-style track / maintenance toggle)
        .child(
            view()
                .pt_2p5()
                .border_t_1()
                .border_color(ui::border_color)
                .child(settings_row(
                    "settings-row-local-update-mode",
                    "更新策略",
                    move || {
                        SharedString::from(
                            store
                                .read(|app| app.preferences.local_update_mode.description())
                                .to_owned(),
                        )
                    },
                    segmented_control(
                        "settings-local-update-mode",
                        LocalUpdateMode::ALL
                            .iter()
                            .map(|m| (m.id(), m.label()))
                            .collect(),
                        move || store.read(|app| app.preferences.local_update_mode.id()),
                        move |id| {
                            if let Some(m) =
                                LocalUpdateMode::ALL.into_iter().find(|m| m.id() == id)
                            {
                                store.set_local_update_mode(m);
                            }
                        },
                    ),
                )),
        )
}

fn diagnostics_section(store: AppStore) -> impl IntoElement {
    let rows = computed(move || store.read(diagnostics_rows));
    let version = store.read_untracked(|app| {
        let commit = app.running_desktop_commit();
        if is_concrete_sha(commit) {
            format!("v{} · {}", env!("CARGO_PKG_VERSION"), short_sha(commit))
        } else {
            format!("v{}", env!("CARGO_PKG_VERSION"))
        }
    });
    let version_copy = version.clone();
    view()
        .test_id("settings-diagnostics")
        .gap_6()
        // Version header
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .px_4()
                .py_4()
                .rounded(px(12.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(ui::icons::logo(22.0))
                        .child(
                            text("UnTread 桌面端")
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                        )
                        .child(ui::controls::chip_button(
                            "diagnostics-version-badge",
                            version,
                            || false,
                            move || store.copy_text(version_copy.clone(), "版本号"),
                        )),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(quiet_button(
                            "diagnostics-refresh-btn",
                            "刷新诊断",
                            || false,
                            move || {
                                store.read(|app| {
                                    app.diagnostics_loading
                                        || !app.session.connection.state().is_connected()
                                })
                            },
                            move || store.refresh_hub_diagnostics(),
                        ))
                        .child(action_button(
                            "diagnostics-copy-btn",
                            "复制诊断摘要",
                            false,
                            || false,
                            move || {
                                let summary =
                                    store.read_untracked(|app| app.format_diagnostics_summary());
                                store.copy_text(summary, "诊断摘要");
                            },
                        )),
                ),
        )
        // T3 Code-style local `main` auto-update card
        .child(local_update_card(store))
        // Stat strip
        .child(when(
            move || store.read(|app| app.hub_diagnostics.is_some()),
            move || {
                view()
                    .test_id("diagnostics-stats")
                    .flex_row()
                    .gap_3()
                    .child(stat_tile("主端版本", move || {
                        store.read(|app| {
                            app.hub_diagnostics
                                .as_ref()
                                .map(|d| format!("v{}", d.hub_version))
                                .unwrap_or_default()
                        })
                    }))
                    .child(stat_tile("运行时长", move || {
                        store.read(|app| {
                            app.hub_diagnostics
                                .as_ref()
                                .map(|d| format_uptime(d.uptime_secs))
                                .unwrap_or_default()
                        })
                    }))
                    .child(stat_tile("ut.db", move || {
                        store.read(|app| {
                            app.hub_diagnostics
                                .as_ref()
                                .map(|d| format_bytes(d.db_size_bytes))
                                .unwrap_or_default()
                        })
                    }))
                    .child(stat_tile("ut-kb", move || {
                        store.read(|app| {
                            app.hub_diagnostics
                                .as_ref()
                                .map(|d| format_bytes(d.kb_size_bytes))
                                .unwrap_or_default()
                        })
                    }))
            },
        ))
        .child(when(
            move || store.read(|app| app.hub_diagnostics.is_none()),
            move || {
                text(move || {
                    store.read(|app| {
                        SharedString::from(if app.diagnostics_loading {
                            "正在读取主端诊断…"
                        } else {
                            "还没有拿到主端诊断：连上主端后点「刷新诊断」"
                        })
                    })
                })
                .test_id("diagnostics-pending")
                .px_1()
                .text_xs()
                .text_color(ui::muted_fg)
            },
        ))
        .child(list_card(
            "diagnostics-rows",
            each(
                rows,
                |(title, _): &(&'static str, String)| (*title).to_owned(),
                |row, _| {
                    let title = row.get_untracked().0;
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .px_4()
                        .py_2p5()
                        .border_t_1()
                        .border_color(ui::border_color)
                        .child(text(title).text_sm().text_color(ui::muted_fg))
                        .child(
                            text(move || row.with(|r| SharedString::from(r.1.clone())))
                                .flex_shrink(1.0)
                                .number_of_lines(1)
                                .text_sm()
                                .tabular_nums()
                                .text_color(ui::fg),
                        )
                },
            ),
        ))
}

fn stat_tile(label: &'static str, value: impl Fn() -> String + 'static) -> impl IntoElement {
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap_1()
        .px_3()
        .py_3()
        .rounded(px(12.0))
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        .child(text(label).text_xs().text_color(ui::muted_fg))
        .child(
            text(move || SharedString::from(value()))
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .tabular_nums()
                .number_of_lines(1)
                .text_color(ui::fg),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_offsets_and_sizes_format_for_humans() {
        assert_eq!(format_utc_offset(480), "UTC+8");
        assert_eq!(format_utc_offset(-330), "UTC-5:30");
        assert_eq!(timezone_label(None), "UTC+8 东八区（默认）");
        assert_eq!(timezone_label(Some(345)), "UTC+5:45");
        assert_eq!(format_bytes(262_144), "256 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024 / 2), "1.5 MB");
        assert_eq!(format_uptime(3_600), "1 小时 0 分");
        assert_eq!(format_interval(300), "每 5 分钟");
        assert_eq!(calm_error("boom\nstack"), "boom");
        assert_eq!(sanitize_id("mail:demo_work"), "mail-demo_work");
    }

    #[test]
    fn browser_words_find_the_skills_section() {
        for q in ["浏览器", "浏览器协作", "Browser", "browser mcp", "playwright"] {
            assert!(
                settings_matches(q).contains(&SettingsSection::Skills),
                "{q}"
            );
        }
        assert!(!settings_matches("深色").contains(&SettingsSection::Skills));
        assert!(settings_matches("自动更新").contains(&SettingsSection::Diagnostics));
        assert!(settings_matches("main").contains(&SettingsSection::Diagnostics));
        assert_eq!(settings_matches(""), SettingsSection::ALL.to_vec());
    }

    #[test]
    fn new_hub_sections_sit_in_their_rail_groups() {
        assert_eq!(SettingsSection::ALL.len(), 13);
        assert!(settings_matches("飞书").contains(&SettingsSection::Feishu));
        assert!(settings_matches("cron").contains(&SettingsSection::Jobs));
        assert_eq!(SettingsSection::Feishu.group(), SettingsGroup::Connections);
        assert_eq!(SettingsSection::Jobs.group(), SettingsGroup::Agents);
    }

    #[test]
    fn choices_map_hub_values_and_leave_off_preset_values_unlit() {
        assert_eq!(choice_id(FEISHU_INTERVAL_CHOICES, 120), "120");
        assert_eq!(choice_id(FEISHU_INTERVAL_CHOICES, 90), "");
        assert_eq!(choice_value(MAIL_INTERVAL_CHOICES, "1800"), Some(1_800));
        assert_eq!(choice_value(MAIL_INTERVAL_CHOICES, "nope"), None);
        assert_eq!(choice_options(TRIAGE_BATCH_CHOICES).len(), 3);
    }

    #[test]
    fn feishu_internal_ids_never_reach_the_screen() {
        assert!(is_internal_id("oc_1234abcd"));
        assert!(!is_internal_id("港湾交付群"));
        assert_eq!(
            redact_ids("chat oc_1234abcd not found (user ou_99887766)"),
            "chat [已隐藏] not found (user [已隐藏])"
        );
        let hidden = KnownFeishuChatView {
            key: "oc_1234abcd".into(),
            name: "oc_1234abcd".into(),
            chat_type: "p2p".into(),
            muted: true,
        };
        assert_eq!(chat_display_name(&hidden), "未命名会话");
        assert!(chat_slug(&hidden).starts_with("hidden-"));
        assert!(!chat_slug(&hidden).contains("oc_"));
        assert_eq!(chat_type_label(&hidden.chat_type), "私聊");
        assert_eq!(mute_entry_label("oc_77665544", &[]), "未识别的会话（编号已隐藏）");
        assert_eq!(mute_entry_label("oc_1234abcd", &[hidden]), "未命名会话");
        assert_eq!(name_slug("港湾 交付群"), "港湾-交付群");
    }

    #[test]
    fn mute_list_edits_match_by_key_or_name() {
        let chat = KnownFeishuChatView {
            key: "harbor".into(),
            name: "港湾交付群".into(),
            chat_type: "group".into(),
            muted: true,
        };
        let list = vec!["港湾交付群".to_owned(), "闲聊测试群".to_owned(), "harbor".to_owned()];
        assert_eq!(mute_list_without(&list, &chat), vec!["闲聊测试群".to_owned()]);
        assert_eq!(mute_list_with(&list, "harbor").len(), 3);
        assert_eq!(mute_list_with(&list, "新群").last().map(String::as_str), Some("新群"));
    }

    #[test]
    fn repo_inputs_accept_plain_paths_only() {
        assert!(valid_repo_path("example-org/harbor-web", 2));
        assert!(!valid_repo_path("example-org/harbor/web", 2));
        assert!(valid_repo_path("infra/sub/berth-plan", 8));
        assert!(!valid_repo_path("not a repo", 2));
        assert!(!valid_repo_path("https://example.com/a", 8));
        assert!(!valid_repo_path("-flag/repo", 2));
        assert!(!valid_repo_path("org/-repo", 2));
        assert!(!valid_repo_path("org/..", 2));
        assert!(!valid_repo_path("./repo", 2));
        assert!(valid_repo_host(""));
        assert!(valid_repo_host("gitlab.example.com"));
        assert!(!valid_repo_host("gitlab example"));
        assert!(!valid_repo_host("-evil.example.com"));
        assert!(!valid_repo_host(".example.com"));
        assert!(!valid_repo_host("example.com."));
        let repo = GitlabRepoView {
            host: Some("gitlab.example.com".into()),
            project: "infra/berth-plan".into(),
        };
        assert_eq!(gitlab_label(&repo), "gitlab.example.com/infra/berth-plan");
    }

    #[test]
    fn role_editor_locks_self_roles_and_offers_cross_check_to_review_only() {
        assert!(role_is_hub_only(RoleName::LensRead));
        assert!(role_is_hub_only(RoleName::Dream));
        assert!(!role_is_hub_only(RoleName::Main));
        assert!(!node_choices_for(RoleName::Main).iter().any(|(id, _)| *id == "hub"));
        assert!(!node_choices_for(RoleName::Patrol).iter().any(|(id, _)| *id == "hub"));
        assert!(node_choices_for(RoleName::Triage).iter().any(|(id, _)| *id == "hub"));
        let has_cross = |role| {
            role_agent_options(role, "agy")
                .iter()
                .any(|o| o.value == AGENT_OTHER_THAN_PRODUCER)
        };
        assert!(has_cross(RoleName::Review));
        assert!(!has_cross(RoleName::Main));
        let custom = role_agent_options(RoleName::Main, "my-agent");
        assert!(custom.iter().any(|o| o.value == "my-agent"));
        assert_eq!(custom.last().map(|o| o.value.as_str()), Some(AGENT_CUSTOM));

        let binding = |node| RoleBinding {
            agent: AgentChoice::Fixed("agy".into()),
            model: None,
            node,
            note: None,
        };
        assert_eq!(binding_node_value(None), "default");
        assert_eq!(binding_node_value(Some(&binding(None))), "default");
        assert_eq!(
            binding_node_value(Some(&binding(Some(NodeSel::Keyword(NodeKeyword::Hub))))),
            "hub"
        );
        assert_eq!(
            binding_node_value(Some(&binding(Some(NodeSel::Named(
                ut_protocol::api::project::NamedNode {
                    node: "demo-node".into()
                }
            ))))),
            NODE_NAMED
        );
        assert_eq!(binding_agent_value(&binding(None)), "agy");
        assert_eq!(agent_display(""), "选择智能体");
    }

    #[test]
    fn job_lines_read_for_humans() {
        assert_eq!(lane_label("console:main"), "主对话");
        assert_eq!(lane_label("task:cleanup"), "任务线程 cleanup");
        let job = ScheduledJobView {
            name: "night_cleanup".into(),
            schedule_label: "每天 03:00".into(),
            action: "cleanup".into(),
            lane: "task:cleanup".into(),
            enabled: false,
            next_run_at: None,
            last_run_at: None,
            last_error: None,
        };
        assert_eq!(job_times(&job, 0, 480), "已暂停 · 还没有运行过");
        assert_eq!(format_ago(120_000, 0), "2 分钟前");
        assert_eq!(format_ago(0, 5_000), "刚刚");
        assert_eq!(hub_tz_label("Asia/Tokyo"), "东京 · Asia/Tokyo");
        assert_eq!(hub_tz_label("Pacific/Auckland"), "Pacific/Auckland");
    }

    #[test]
    fn browser_status_reads_off_until_a_profile_enables_a_server() {
        let entry = |kind: &str, enabled: bool| BrowserMcpEntryView {
            name: "demo-browser".into(),
            kind: kind.into(),
            transport: "stdio".into(),
            installed: true,
            enabled,
            status_label: String::new(),
        };
        let mut status = BrowserMcpStatusView {
            ready_count: 1,
            opt_in_note: String::new(),
            entries: vec![entry("cli", true)],
        };
        assert!(!browser_mcp_configured(&status));
        assert_eq!(browser_mcp_summary(None, true), "正在检测本机浏览器工具…");
        status.entries.push(entry("mcp", true));
        assert!(browser_mcp_configured(&status));
        assert_eq!(
            browser_mcp_summary(Some(&status), false),
            "代理配置已接入 demo-browser（节点端主动注入单独控制）"
        );
    }
}
