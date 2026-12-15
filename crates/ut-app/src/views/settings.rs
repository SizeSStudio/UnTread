//! Dedicated Settings workspace, modelled on T3 Code's `SettingsSidebarNav` +
//! `SettingsPageContainer`: a left rail (back, live search, four grouped section lists) beside a
//! scrollable surface of quiet hairline cards, one per section.

use nsh_core::{platform::Os, prelude::*};
use ut_client::app_state::{
    AGENT_PRESET_DEFAULT, AgentModelGroup, DESKTOP_SHORTCUTS, SettingsGroup, SettingsSection,
    THINKING_DEFAULT, agent_spec_from_value, format_clock, format_day_label, format_kb_engine,
    format_role_binding, format_role_name, local_day, thinking_label, thinking_levels_for,
};
use ut_client::preferences::{FontScale, NotificationMode, SendShortcut, ThemeMode};
use ut_protocol::api::types::{LaneId, ProjectId, RoleName};
use ut_protocol::api::views::{
    BrowserMcpEntryView, BrowserMcpStatusView, ExternalSourceStatusView,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        MenuOption, action_button, empty_state, ime_input_field, kbd_badge, menu_select,
        pill_badge, quiet_button, segmented_control, settings_group, settings_row, status_dot,
        toggle_switch,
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

/// [`SettingsSection::search`] plus the browser words, which land on 技能与 MCP.
fn settings_matches(query: &str) -> Vec<SettingsSection> {
    let mut found = SettingsSection::search(query);
    let q = query.trim().to_lowercase();
    if !q.is_empty()
        && !found.contains(&SettingsSection::Skills)
        && BROWSER_SEARCH_TERMS
            .iter()
            .any(|t| t.to_lowercase().contains(&q))
    {
        found.push(SettingsSection::Skills);
        found.sort_by_key(|s| SettingsSection::ALL.iter().position(|a| a == s));
    }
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
                            .child(when(is(SettingsSection::Sources), move || {
                                sources_section(store)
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

fn rules_section(store: AppStore) -> impl IntoElement {
    let roles = computed(move || {
        store.read(|app| {
            app.session
                .store
                .roles
                .as_ref()
                .map(|r| {
                    r.roles
                        .iter()
                        .map(|(name, b)| {
                            (
                                *name,
                                format_role_binding(b),
                                b.note.clone().unwrap_or_default(),
                                r.native_tools_open.contains(name),
                            )
                        })
                        .collect::<Vec<_>>()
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
                    text("roles.yaml 角色映射")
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
                        |(name, ..): &(RoleName, String, String, bool)| {
                            format_role_name(*name).to_owned()
                        },
                        |row, _| {
                            let name = format_role_name(row.get_untracked().0);
                            view()
                                .test_id(&format!("rule-role-{name}"))
                                .flex_row()
                                .items_center()
                                .justify_between()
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
                                            text(name)
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .font_family("ui-monospace")
                                                .text_color(ui::fg),
                                        )
                                        .child(
                                            text(move || {
                                                row.with(|r| {
                                                    SharedString::from(if r.2.is_empty() {
                                                        "未写说明".to_owned()
                                                    } else {
                                                        r.2.clone()
                                                    })
                                                })
                                            })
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
                                        .child(
                                            text(move || {
                                                row.with(|r| SharedString::from(r.1.clone()))
                                            })
                                            .text_xs()
                                            .font_family("ui-monospace")
                                            .text_color(ui::muted_fg),
                                        )
                                        .child(when(
                                            move || row.with(|r| r.3),
                                            || {
                                                view()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap_1()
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
                                )
                        },
                    ),
                )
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
}

fn source_row(
    store: AppStore,
    src: ReadSignal<ExternalSourceStatusView>,
    syncing: Memo<bool>,
) -> impl IntoElement {
    let initial = src.get_untracked();
    let id = sanitize_id(&initial.id);
    let error_id = format!("source-error-{id}");
    let kind = initial.kind;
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

fn diagnostics_section(store: AppStore) -> impl IntoElement {
    let rows = computed(move || store.read(diagnostics_rows));
    let version = format!("v{}", env!("CARGO_PKG_VERSION"));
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
        assert_eq!(settings_matches(""), SettingsSection::ALL.to_vec());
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
