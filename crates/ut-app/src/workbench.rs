//! Root desktop workbench shell assembling the sidebar rail, routed center workspace, on-demand
//! right-hand contextual `活页` (Inspector), `⌘K` command palette, and single-slot toast (12 §5.1, D26).

use nsh_core::{
    element::desktop::{current_window, on_reopen},
    keymap::When,
    prelude::*,
};
use ut_client::app_state::{
    DESKTOP_SHORTCUTS, DesktopAppState, DesktopRoute, InspectorState, KB_SEARCH_MIN_CHARS,
    PaletteItem, PaletteTarget, ProjectMode, SeatModalTab, SettingsSection, ToastTone,
    UNGROUPED_PROJECT_LABEL, format_kb_engine, format_kb_freshness, format_role_binding,
    format_role_name, format_seat_badge,
};
use ut_protocol::api::types::RoleName;
use ut_protocol::api::views::KbHitView;

use crate::store::AppStore;
use crate::ui::{
    self,
    app_menu::install_app_menu,
    controls::{
        MenuOption, action_button, clickable_row, empty_state, eyebrow_text, filter_pill,
        focused_ime_input_field, icon_button, ime_input_field, menu_select, pill_badge,
        quiet_button, section_label, status_dot,
    },
    dock::{floating_pane_divider, pane_divider},
    icons::Icon,
    notify::install_desktop_notifications,
    probe::{attach_probe_hooks, note_first_layout},
    tray::install_tray,
};
use crate::views::{
    assist::skills_panel,
    board::board_view,
    chart::chart_view,
    five_rings::five_rings_view,
    inspector::inspector_panel,
    knowledge::knowledge_view,
    main_chat::main_chat_view,
    pairing::{pairing_panel, pairing_view},
    project::project_workbench_view,
    seat::{seat_panel, seat_view},
    settings::settings_view,
    sidebar::sidebar_view,
    terminal::terminal_drawer,
    thread::{external_sessions_modal, secondary_split_pane_view},
    today::today_view,
    waiting::waiting_view,
};

fn sanitize_cmdk_id(raw: &str) -> String {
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

fn main_panel(store: AppStore) -> AnyElement {
    let route = computed(move || store.read(|app| app.route.clone()));
    let inspector_open = computed(move || store.read(|app| app.inspector.is_some()));
    let split_open = computed(move || store.read(|app| app.secondary_lane.is_some()));
    let drag_from = stored(0.0_f32);
    let split_drag_from = stored(0.5_f32);

    let sidebar_open = computed(move || store.read(|app| !app.sidebar_collapsed));
    let floating_pane = ui::tokens::uses_inset_pane();

    view()
        .test_id("main-stage")
        .flex_1()
        .flex_row()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .style_when(
            move || floating_pane && sidebar_open.get(),
            |s| {
                s.rounded_tl(px(16.0))
                    .rounded_bl(px(16.0))
                    .border_curve(BorderCurve::Continuous)
                    .border_l_1()
                    .border_color(ui::tokens::subtle_edge)
                    .overflow_hidden()
                    .shadow_sm()
            },
        )
        .on_layout(move |b: &Bounds<Points>| {
            if store.stage_width.get_untracked() != b.size.width.0 {
                store.stage_width.set(b.size.width.0);
            }
        })
        .child(
            view()
                .flex_1()
                .flex_col()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .bg(ui::surface_bg)
                .child(
                    view()
                        .flex_1()
                        .flex_row()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .bg(ui::surface_bg)
                        .child(
                            view()
                                .flex_grow(move || {
                                    if split_open.get() {
                                        store.read(|app| app.split_ratio)
                                    } else {
                                        1.0
                                    }
                                })
                                .basis(px(0.0))
                                .min_w(px(0.0))
                                .min_h(px(0.0))
                                .bg(ui::surface_bg)
                                .child(when(
                                    move || matches!(route.get(), DesktopRoute::Today),
                                    move || today_view(store),
                                ))
                                .child(when(
                                    move || matches!(route.get(), DesktopRoute::MainChat),
                                    move || main_chat_view(store),
                                ))
                                .child(when(
                                    move || matches!(route.get(), DesktopRoute::Waiting),
                                    move || waiting_view(store),
                                ))
                                .child(when(
                                    move || matches!(route.get(), DesktopRoute::Seat),
                                    move || seat_view(store),
                                ))
                                .child(when(
                                    move || matches!(route.get(), DesktopRoute::Pairing),
                                    move || pairing_view(store),
                                ))
                                .child(when(
                                    move || matches!(route.get(), DesktopRoute::Project { .. }),
                                    move || project_workbench_view(store),
                                ))
                                .child(when(
                                    move || matches!(route.get(), DesktopRoute::Settings(_)),
                                    move || settings_view(store),
                                ))
                                .child(when(
                                    move || matches!(route.get(), DesktopRoute::Knowledge),
                                    move || knowledge_view(store),
                                ))
                                .child(when(
                                    move || matches!(route.get(), DesktopRoute::Board),
                                    move || board_view(store),
                                ))
                                .child(when(
                                    move || matches!(route.get(), DesktopRoute::FiveRings),
                                    move || five_rings_view(store),
                                ))
                                .child(when(
                                    move || matches!(route.get(), DesktopRoute::Chart),
                                    move || chart_view(store),
                                )),
                        )
                        .child(when(
                            move || split_open.get(),
                            move || {
                                pane_divider(
                                    "stage-split-divider",
                                    "拖动调整左右分屏比例",
                                    move || {
                                        split_drag_from
                                            .replace(store.read_untracked(|app| app.split_ratio));
                                    },
                                    move |dx| {
                                        let total = store.stage_width.get_untracked().max(640.0);
                                        store.set_split_ratio(split_drag_from.get() + dx / total);
                                    },
                                )
                            },
                        ))
                        .child(when(
                            move || split_open.get(),
                            move || {
                                view()
                                    .flex_grow(move || 1.0 - store.read(|app| app.split_ratio))
                                    .basis(px(0.0))
                                    .min_w(px(280.0))
                                    .min_h(px(0.0))
                                    .child(secondary_split_pane_view(store))
                            },
                        )),
                )
                .child(terminal_drawer(store)),
        )
        // `活页` divider: drag left to widen (320 pt … 78% of the stage); `½` / `⅔` snap back.
        .child(when(
            move || inspector_open.get(),
            move || {
                pane_divider(
                    "inspector-resize-divider",
                    "拖动调整活页宽度",
                    move || {
                        drag_from.replace(store.inspector_width_px.get_untracked());
                    },
                    move |dx| store.set_inspector_custom_width(drag_from.get() - dx),
                )
            },
        ))
        .child(when(
            move || inspector_open.get(),
            move || inspector_panel(store),
        ))
        .into_element()
}

/// Left column: the sidebar at its dragged width with a divider on its edge, or a thin rail with
/// the button that opens it again (`⌘B`).
fn sidebar_column(store: AppStore) -> impl IntoElement {
    let collapsed = computed(move || store.read(|app| app.sidebar_collapsed));
    let drag_from = stored(0.0_f32);
    view()
        .flex_row()
        .h_full()
        .flex_shrink_0()
        .child(when(
            move || !collapsed.get(),
            move || {
                view()
                    .test_id("sidebar-pane")
                    .h_full()
                    .w(move || px(store.read(|app| app.sidebar_width)))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .child(sidebar_view(store))
            },
        ))
        .child(when(
            move || !collapsed.get(),
            move || {
                if ui::tokens::uses_inset_pane() {
                    floating_pane_divider(
                        "sidebar-resize-divider",
                        "拖动调整侧边栏宽度",
                        move || {
                            drag_from.replace(store.read_untracked(|app| app.sidebar_width));
                        },
                        move |dx| store.set_sidebar_width(drag_from.get() + dx),
                    )
                    .into_element()
                } else {
                    pane_divider(
                        "sidebar-resize-divider",
                        "拖动调整侧边栏宽度",
                        move || {
                            drag_from.replace(store.read_untracked(|app| app.sidebar_width));
                        },
                        move |dx| store.set_sidebar_width(drag_from.get() + dx),
                    )
                    .into_element()
                }
            },
        ))
        .child(when(
            move || collapsed.get(),
            move || {
                view()
                    .test_id("sidebar-rail")
                    .h_full()
                    .w(px(40.0))
                    .items_center()
                    .gap_2()
                    .pt_3()
                    .bg(ui::sidebar_bg)
                    .border_r_1()
                    .border_color(ui::border_color)
                    .child(icon_button(
                        "sidebar-expand-btn",
                        Icon::Panel,
                        "展开侧边栏（⌘B）",
                        || false,
                        || false,
                        move || store.toggle_sidebar(),
                    ))
                    .child(when(
                        move || store.read(|app| app.unread_thread_count() > 0),
                        move || {
                            view()
                                .test_id("sidebar-rail-unread")
                                .role(AccessibilityRole::Button)
                                .label("有未读新回复，点击展开侧边栏")
                                .px_1p5()
                                .py_0p5()
                                .rounded_full()
                                .bg(ui::status_unread_soft)
                                .on_press(move || store.toggle_sidebar())
                                .child(
                                    text(move || {
                                        SharedString::from(format!(
                                            "{}",
                                            store.read(|app| app.unread_thread_count())
                                        ))
                                    })
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::status_unread_color),
                                )
                        },
                    ))
            },
        ))
}

/// `§ heading · snippet`, leaving the heading segment out when a hit has none.
fn kb_hit_detail(heading: &str, snippet: &str) -> String {
    match heading.trim() {
        "" => snippet.to_owned(),
        h => format!("§ {h} · {snippet}"),
    }
}

/// Plain-language engine / freshness pill for the `⌘K` KB section.
fn kb_provenance_label(engine: &str, freshness: &str) -> String {
    format!(
        "{} · {}",
        format_kb_engine(engine),
        format_kb_freshness(freshness)
    )
}

/// Fixed height of the `⌘K` result list. The card is auto-height, so a `flex_1` list inside it
/// resolves to 0 pt (flex-basis 0, no definite parent height): the list needs a definite height.
const CMDK_RESULTS_HEIGHT: f32 = 340.0;

/// Live `ut-kb` section of `⌘K` (read-only hits; selecting one opens it in the `活页`).
fn kb_palette_section(store: AppStore) -> impl IntoElement {
    // Several chunks of one document can share `(artifact_id, heading)`: key rows by position too.
    let hits = computed(move || {
        store.read(|app| {
            app.kb_search_reply
                .as_ref()
                .map(|r| r.hits.iter().cloned().enumerate().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let nav_len = computed(move || store.read(|app| app.command_palette_results().len()));
    view()
        .test_id("cmdk-kb-section")
        .gap_0p5()
        .pt_2()
        .mt_1()
        .border_t_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px_2p5()
                .py_1()
                .child(section_label("知识库"))
                .child(eyebrow_text(move || {
                    store.read(|app| {
                        SharedString::from(match (&app.kb_search_reply, &app.kb_overview) {
                            (Some(r), _) => kb_provenance_label(&r.source, &r.freshness),
                            (None, Some(o)) => kb_provenance_label(&o.engine, &o.freshness),
                            (None, None) => "本地知识库".to_owned(),
                        })
                    })
                })),
        )
        .child(when(
            move || store.read(|app| app.kb_search_loading),
            || {
                text("搜索知识库…")
                    .test_id("cmdk-kb-loading")
                    .px_2p5()
                    .py_1p5()
                    .text_xs()
                    .text_color(ui::muted_fg)
            },
        ))
        .child(when(
            move || store.read(|app| app.kb_search_error.is_some()),
            move || {
                text(move || {
                    store.read(|app| {
                        SharedString::from(format!(
                            "知识库搜索失败：{}",
                            app.kb_search_error.clone().unwrap_or_default()
                        ))
                    })
                })
                .test_id("cmdk-kb-error")
                .px_2p5()
                .py_1p5()
                .text_xs()
                .text_color(ui::status_danger_color)
            },
        ))
        .child(when(
            move || {
                store.read(|app| {
                    app.kb_search_reply
                        .as_ref()
                        .is_some_and(|r| r.hits.is_empty())
                })
            },
            || {
                text("知识库无匹配")
                    .test_id("cmdk-kb-empty")
                    .px_2p5()
                    .py_1p5()
                    .text_xs()
                    .text_color(ui::muted_fg)
            },
        ))
        .child(each(
            hits,
            |(idx, h): &(usize, KbHitView)| (*idx, h.artifact_id.clone(), h.heading.clone()),
            move |row, _| {
                let (idx, init) = row.get_untracked();
                let tid = format!("cmdk-kb-{idx}-{}", sanitize_cmdk_id(&init.artifact_id));
                clickable_row(
                    &tid,
                    move || {
                        store.read(|app| app.palette_selected_index()) == Some(nav_len.get() + idx)
                    },
                    move || store.select_palette_item(PaletteTarget::KbHit(row.get_untracked().1)),
                    view()
                        .px_2p5()
                        .py_2()
                        .gap_0p5()
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    text(move || {
                                        row.with(|(_, h)| SharedString::from(h.title.clone()))
                                    })
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .number_of_lines(1)
                                    .text_color(ui::fg),
                                )
                                .child(pill_badge(
                                    move || row.with(|(_, h)| SharedString::from(h.domain.clone())),
                                    false,
                                )),
                        )
                        .child(
                            text(move || {
                                row.with(|(_, h)| {
                                    SharedString::from(kb_hit_detail(&h.heading, &h.snippet))
                                })
                            })
                            .text_xs()
                            .number_of_lines(1)
                            .text_color(ui::muted_fg),
                        ),
                )
            },
        ))
}

fn command_palette_overlay(store: AppStore) -> impl IntoElement {
    let results = computed(move || store.read(|app| app.command_palette_results()));
    let kb_active = computed(move || {
        store.read(|app| app.kb_search_query.chars().count() >= KB_SEARCH_MIN_CHARS)
    });
    // Mounted exactly when the palette opens: type straight away, no click into the field.
    let cmdk_ref = element_ref();
    nsh_core::element::after_render(move || cmdk_ref.focus());
    // Bound only while the palette is mounted, so arrows keep moving carets everywhere else.
    for (key, delta) in [("up", -1_isize), ("down", 1)] {
        on_key_with(
            key,
            KeyOptions {
                when: When::Always,
                repeat: true,
                ..Default::default()
            },
            move |_| store.move_palette_selection(delta),
        );
    }

    view()
        .test_id("cmdk-overlay")
        .absolute()
        .inset(px(0.0))
        .z_index(40)
        .items_center()
        .pt(px(88.0))
        .px_4()
        // The scrim is a sibling under the card, so a press on the card never reaches it.
        .child(
            view()
                .test_id("cmdk-backdrop")
                .absolute()
                .inset(px(0.0))
                .bg(ui::backdrop_color)
                .role(AccessibilityRole::Button)
                .label("关闭命令面板")
                .on_press(move || store.close_command_palette()),
        )
        .child(
            view()
                .test_id("cmdk-card")
                .w_full()
                .max_w(px(560.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .overflow_hidden()
                // Swallow presses on the card's own padding so they never fall through.
                .on_press(|| {})
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2p5()
                        .border_b_1()
                        .border_color(ui::border_color)
                        .child(focused_ime_input_field(
                            "cmdk-input",
                            "搜索项目、线程、待定夺，或知识库…",
                            cmdk_ref,
                            || false,
                            move || store.read(|app| app.command_palette_query.clone()),
                            move |v| store.set_command_palette_query(v.to_owned()),
                            move |_| store.activate_palette_selection(),
                        ))
                        .child(quiet_button(
                            "cmdk-close-btn",
                            "Esc",
                            || false,
                            || false,
                            move || store.close_command_palette(),
                        )),
                )
                .child(
                    scroll()
                        .test_id("cmdk-results")
                        .h(px(CMDK_RESULTS_HEIGHT))
                        .flex_shrink_0()
                        .child(
                            view()
                                .p_2()
                                .gap_0p5()
                                .child(when(
                                    move || results.with(Vec::is_empty) && !kb_active.get(),
                                    || empty_state("没有匹配结果"),
                                ))
                                .child(each(
                                    results,
                                    |item: &PaletteItem| item.id.clone(),
                                    move |item_sig, idx| {
                                        let item_init = item_sig.get_untracked();
                                        let tid = format!(
                                            "cmdk-item-{}",
                                            sanitize_cmdk_id(&item_init.id)
                                        );
                                        let target = item_init.target;
                                        let category = item_init.category;
                                        clickable_row(
                                            &tid,
                                            move || {
                                                store.read(|app| app.palette_selected_index())
                                                    == Some(idx.get())
                                            },
                                            move || store.select_palette_item(target.clone()),
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .px_2p5()
                                                .py_2()
                                                .gap_3()
                                                .child(
                                                    view()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .gap_0p5()
                                                        .child(
                                                            text(move || {
                                                                item_sig.with(|i| {
                                                                    SharedString::from(
                                                                        i.title.clone(),
                                                                    )
                                                                })
                                                            })
                                                            .text_sm()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .number_of_lines(1)
                                                            .text_color(ui::fg),
                                                        )
                                                        .child(
                                                            text(move || {
                                                                item_sig.with(|i| {
                                                                    SharedString::from(
                                                                        i.subtitle.clone(),
                                                                    )
                                                                })
                                                            })
                                                            .text_xs()
                                                            .number_of_lines(1)
                                                            .text_color(ui::muted_fg),
                                                        ),
                                                )
                                                .child(pill_badge(category, false)),
                                        )
                                    },
                                ))
                                .child(when(
                                    move || kb_active.get(),
                                    move || kb_palette_section(store),
                                )),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_1p5()
                        .border_t_1()
                        .border_color(ui::border_color)
                        .bg(ui::card_bg)
                        .child(
                            text("↑↓ 选择 · Enter 打开 · Esc 清空 / 关闭 · 2 字起搜对话正文与知识库")
                                .text_xs()
                                .text_color(ui::muted_fg),
                        ),
                ),
        )
}

/// `长期规则` tab: the hub's `roles.yaml` snapshot — which agent each role runs on, and the
/// light roles that still carry native tools (D22).
fn rules_panel(store: AppStore) -> impl IntoElement {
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
                .map(|r| r.errors.clone())
                .unwrap_or_default()
        })
    });
    scroll().test_id("seat-modal-rules").flex_1().child(
        view()
            .px_5()
            .py_4()
            .gap_3()
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(section_label("roles.yaml 角色映射"))
                    .child(eyebrow_text(move || {
                        store.read(|app| {
                            SharedString::from(
                                app.session
                                    .store
                                    .roles
                                    .as_ref()
                                    .map(|r| format!("快照 {}", r.snapshot_id))
                                    .unwrap_or_else(|| "主还没报来角色快照".to_owned()),
                            )
                        })
                    })),
            )
            .child(when(
                move || errors.with(|e| !e.is_empty()),
                move || {
                    view()
                        .p_3()
                        .gap_1()
                        .rounded(ui::radius)
                        .bg(ui::status_danger_soft)
                        .child(
                            text("规则文件有错，仍沿用上一份快照：")
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::status_danger_color),
                        )
                        .child(each(
                            errors,
                            |e: &String| e.clone(),
                            |e, _| {
                                text(move || SharedString::from(e.get()))
                                    .text_xs()
                                    .text_color(ui::status_danger_color)
                            },
                        ))
                },
            ))
            .child(when(
                move || roles.with(Vec::is_empty),
                || empty_state("暂无角色映射"),
            ))
            .child(each(
                roles,
                |(name, ..): &(RoleName, String, String, bool)| format_role_name(*name).to_owned(),
                |row, _| {
                    let name = format_role_name(row.get_untracked().0);
                    view()
                        .test_id(&format!("rule-role-{name}"))
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .py_2()
                        .border_b_1()
                        .border_color(ui::border_color)
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap_0p5()
                                .child(
                                    text(name)
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .font_family("ui-monospace")
                                        .text_color(ui::fg),
                                )
                                .child(when(
                                    move || row.with(|r| !r.2.is_empty()),
                                    move || {
                                        text(move || row.with(|r| SharedString::from(r.2.clone())))
                                            .text_xs()
                                            .number_of_lines(1)
                                            .text_color(ui::muted_fg)
                                    },
                                )),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .flex_shrink_0()
                                .child(
                                    text(move || row.with(|r| SharedString::from(r.1.clone())))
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
                                            .child(status_dot(ui::status_pending_color))
                                            .child(
                                                text("原生工具未关")
                                                    .text_xs()
                                                    .text_color(ui::status_pending_color),
                                            )
                                    },
                                )),
                        )
                },
            )),
    )
}

/// Centered `席位 · 配对 · 规则 · 技能` modal (Direction A v8 `renderSeatModal`) over a dimmed backdrop.
/// The route under it stays as it was; the backdrop, `×` and `Esc` close it.
fn seat_modal_overlay(store: AppStore) -> impl IntoElement {
    let tab = computed(move || store.read(|app| app.seat_modal_tab));
    view()
        .test_id("seat-modal-overlay")
        .absolute()
        .inset(px(0.0))
        .z_index(45)
        .items_center()
        .justify_center()
        .px_6()
        .py_8()
        .child(
            view()
                .test_id("seat-modal-backdrop")
                .absolute()
                .inset(px(0.0))
                .bg(ui::backdrop_color)
                .role(AccessibilityRole::Button)
                .label("关闭席位面板")
                .on_press(move || store.close_seat_modal()),
        )
        .child(
            view()
                .test_id("seat-modal-card")
                .w_full()
                .max_w(px(760.0))
                .h(px(600.0))
                .max_h(relative(1.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .shadow_lg()
                .overflow_hidden()
                .on_press(|| {})
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_4()
                        .h(px(48.0))
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(ui::border_color)
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_3()
                                .child(
                                    text("席位 · 配对 · 规则 · 技能")
                                        .test_id("seat-modal-title")
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ui::fg),
                                )
                                .child(view().flex_row().items_center().gap_1().children(
                                    SeatModalTab::ALL.into_iter().map(move |t| {
                                        filter_pill(
                                            t.test_id(),
                                            t.label(),
                                            move || tab.get() == t,
                                            move || store.set_seat_modal_tab(t),
                                        )
                                    }),
                                )),
                        )
                        .child(icon_button(
                            "seat-modal-close-btn",
                            Icon::Close,
                            "关闭（Esc）",
                            || false,
                            || false,
                            move || store.close_seat_modal(),
                        )),
                )
                .child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        .child(when(
                            move || tab.get() == SeatModalTab::Seat,
                            move || seat_panel(store, true),
                        ))
                        .child(when(
                            move || tab.get() == SeatModalTab::Pairing,
                            move || pairing_panel(store, true),
                        ))
                        .child(when(
                            move || tab.get() == SeatModalTab::Rules,
                            move || rules_panel(store),
                        ))
                        .child(when(
                            move || tab.get() == SeatModalTab::Skills,
                            move || skills_panel(store),
                        )),
                ),
        )
}

/// Centered `新建项目` modal: create a new business line (auto-creating a local folder) or import
/// an existing workspace directory, with optional group and summary.
fn create_project_modal_overlay(store: AppStore) -> impl IntoElement {
    const GROUP_PREFIX: &str = "group:";
    const GROUP_NONE: &str = "none";
    const GROUP_NEW: &str = "new";

    let creating_new_group =
        computed(move || store.read(|app| app.create_project_modal.creating_new_group));
    let error = computed(move || store.read(|app| app.create_project_modal.error.clone()));
    // Why `创建项目` is greyed out, said next to it instead of only after a failed press.
    let submit_blocker = computed(move || {
        store.read(|app| {
            let m = &app.create_project_modal;
            if app.is_unpaired() {
                Some("本机尚未配对，暂不能新建项目")
            } else if m.name.trim().is_empty() && m.path.trim().is_empty() {
                Some("填写项目名称，或选择一个已有目录")
            } else if m.creating_new_group && m.new_group_name.trim().is_empty() {
                Some("请输入新分组名称")
            } else {
                None
            }
        })
    });

    view()
        .test_id("create-project-modal")
        .absolute()
        .inset(px(0.0))
        .z_index(42)
        .items_center()
        .justify_center()
        .px_6()
        .py_8()
        .child(
            view()
                .test_id("create-project-modal-backdrop")
                .absolute()
                .inset(px(0.0))
                .bg(ui::backdrop_color)
                .role(AccessibilityRole::Button)
                .label("关闭新建项目弹窗")
                .on_press(move || store.close_create_project_modal()),
        )
        .child(
            view()
                .test_id("create-project-modal-card")
                .w_full()
                .max_w(px(520.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .shadow_lg()
                .overflow_hidden()
                .on_press(|| {})
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_4()
                        .h(px(48.0))
                        .border_b_1()
                        .border_color(ui::border_color)
                        .child(
                            text("新建项目")
                                .test_id("create-project-modal-title")
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                        )
                        .child(icon_button(
                            "create-project-close-btn",
                            Icon::Close,
                            "关闭（Esc）",
                            || false,
                            || false,
                            move || store.close_create_project_modal(),
                        )),
                )
                .child(
                    view()
                        .p_4()
                        .gap_3()
                        .child(eyebrow_text(
                            "直接填名称即可新建条线（自动建目录），也可以选已有代码目录导入",
                        ))
                        // 1. Project name
                        .child(
                            view()
                                .gap_1()
                                .child(section_label("项目名称"))
                                .child(ime_input_field(
                                    "create-project-name-input",
                                    "例如：占卜玄学条线",
                                    || false,
                                    move || store.read(|app| app.create_project_modal.name.clone()),
                                    move |v| store.set_create_project_name(v.to_owned()),
                                    move |_| store.submit_create_project(),
                                )),
                        )
                        // 2. Group selector
                        .child(
                            view()
                                .gap_1()
                                .child(section_label("所属分组"))
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(menu_select(
                                            "create-project-group-select",
                                            "选择项目分组",
                                            move || store.read(|app| {
                                                let modal = &app.create_project_modal;
                                                if modal.creating_new_group {
                                                    SharedString::from("新建分组…")
                                                } else {
                                                    SharedString::from(modal.group.clone().unwrap_or_else(|| UNGROUPED_PROJECT_LABEL.to_owned()))
                                                }
                                            }),
                                            220.0,
                                            move || {
                                                let mut opts = Vec::new();
                                                store.read(|app| {
                                                    for g in app.project_group_names() {
                                                        if g != UNGROUPED_PROJECT_LABEL {
                                                            opts.push(MenuOption::new(
                                                                format!("{GROUP_PREFIX}{g}"),
                                                                g,
                                                            ));
                                                        }
                                                    }
                                                });
                                                opts.push(MenuOption::new(
                                                    GROUP_NONE,
                                                    UNGROUPED_PROJECT_LABEL,
                                                ));
                                                opts.push(MenuOption::new(GROUP_NEW, "新建分组…"));
                                                opts
                                            },
                                            move || {
                                                store.read(|app| {
                                                    if app.create_project_modal.creating_new_group {
                                                        Some(GROUP_NEW.to_owned())
                                                    } else if let Some(g) =
                                                        &app.create_project_modal.group
                                                    {
                                                        Some(format!("{GROUP_PREFIX}{g}"))
                                                    } else {
                                                        Some(GROUP_NONE.to_owned())
                                                    }
                                                })
                                            },
                                            || false,
                                            move |v: &str| {
                                                if v == GROUP_NEW {
                                                    store.begin_create_project_new_group();
                                                } else if v == GROUP_NONE {
                                                    store.set_create_project_group(None);
                                                } else if let Some(g) =
                                                    v.strip_prefix(GROUP_PREFIX)
                                                {
                                                    store.set_create_project_group(Some(
                                                        g.to_owned(),
                                                    ));
                                                }
                                            },
                                        ))
                                        .child(when(
                                            move || creating_new_group.get(),
                                            move || {
                                                view().flex_1().child(ime_input_field(
                                                    "create-project-new-group-input",
                                                    "输入新分组名称…",
                                                    || false,
                                                    move || {
                                                        store.read(|app| {
                                                            app.create_project_modal
                                                                .new_group_name
                                                                .clone()
                                                        })
                                                    },
                                                    move |v| {
                                                        store.set_create_project_new_group_name(
                                                            v.to_owned(),
                                                        )
                                                    },
                                                    move |_| store.submit_create_project(),
                                                ))
                                            },
                                        )),
                                ),
                        )
                        // 3. Optional workspace directory
                        .child(
                            view()
                                .gap_1()
                                .child(section_label("工作目录（可选，留空自动创建）"))
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .child(view().flex_1().child(ime_input_field(
                                            "create-project-path-input",
                                            "留空自动建目录，或点右侧选择已有文件夹…",
                                            || false,
                                            move || {
                                                store.read(|app| {
                                                    app.create_project_modal.path.clone()
                                                })
                                            },
                                            move |v| store.set_create_project_path(v.to_owned()),
                                            move |_| store.submit_create_project(),
                                        )))
                                        .child(quiet_button(
                                            "create-project-pick-dir-btn",
                                            "选择目录…",
                                            || false,
                                            || false,
                                            move || store.pick_create_project_directory(),
                                        )),
                                )
                                .child(eyebrow_text(move || {
                                    store.read(|app| {
                                        if !app.create_project_modal.path.trim().is_empty() {
                                            return SharedString::default();
                                        }
                                        let g = if app.create_project_modal.creating_new_group {
                                            Some(app.create_project_modal.new_group_name.as_str())
                                        } else {
                                            app.create_project_modal.group.as_deref()
                                        };
                                        let preview = app.suggested_project_dir(
                                            &app.create_project_modal.name,
                                            g,
                                        );
                                        SharedString::from(format!("默认将创建目录：{preview}"))
                                    })
                                })),
                        )
                        // 4. Optional one-line summary / scope
                        .child(
                            view()
                                .gap_1()
                                .child(section_label("一句话定位 / 背景（可选）"))
                                .child(ime_input_field(
                                    "create-project-summary-input",
                                    "这个条线做什么、边界是什么…",
                                    || false,
                                    move || {
                                        store.read(|app| app.create_project_modal.summary.clone())
                                    },
                                    move |v| store.set_create_project_summary(v.to_owned()),
                                    move |_| store.submit_create_project(),
                                )),
                        )
                        // Error notice
                        .child(when(
                            move || error.with(Option::is_some),
                            move || {
                                text(move || {
                                    SharedString::from(error.get().unwrap_or_default())
                                })
                                .test_id("create-project-error")
                                .text_xs()
                                .text_color(ui::status_danger_color)
                            },
                        ))
                        // Footer actions
                        .child(
                            view()
                                .pt_2()
                                .border_t_1()
                                .border_color(ui::border_color)
                                .flex_row()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .child(when(
                                    move || submit_blocker.with(Option::is_some),
                                    move || {
                                        view()
                                            .test_id("create-project-submit-hint")
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .child(
                                                text(move || {
                                                    SharedString::from(
                                                        submit_blocker.get().unwrap_or(""),
                                                    )
                                                })
                                                .number_of_lines(1)
                                                .text_xs()
                                                .text_color(ui::muted_fg),
                                            )
                                    },
                                ))
                                .child(quiet_button(
                                    "create-project-cancel-btn",
                                    "取消",
                                    || false,
                                    || false,
                                    move || store.close_create_project_modal(),
                                ))
                                .child(action_button(
                                    "create-project-submit-btn",
                                    "创建项目",
                                    true,
                                    move || submit_blocker.with(Option::is_some),
                                    move || store.submit_create_project(),
                                )),
                        ),
                ),
        )
}

/// Floating single-slot toast. It sits just under the top bar, clear of every bottom composer and
/// sticky footer (dossier `开线程跟进`, outbox send), and clears itself (`ToastNotice::expires_at`).
/// The global 3-second `随手记` sheet (`⌘⇧N`): one focused line, Enter / `⌘Enter` keeps it,
/// `Esc` drops it. Either way the field is emptied before the sheet goes.
fn quick_note_overlay(store: AppStore) -> impl IntoElement {
    let input_ref = element_ref();
    nsh_core::element::after_render(move || input_ref.focus());
    view()
        .test_id("quick-note-modal")
        .absolute()
        .inset(px(0.0))
        .z_index(46)
        .items_center()
        .pt(px(120.0))
        .px_4()
        .child(
            view()
                .test_id("quick-note-backdrop")
                .absolute()
                .inset(px(0.0))
                .bg(ui::backdrop_color)
                .role(AccessibilityRole::Button)
                .label("关闭随手记")
                .on_press(move || store.close_quick_note()),
        )
        .child(
            view()
                .test_id("quick-note-card")
                .w_full()
                .max_w(px(520.0))
                .gap_3()
                .p_4()
                .rounded(px(10.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .shadow_lg()
                .on_press(|| {})
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            text("随手记")
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                        )
                        .child(
                            text("Enter 记下 · Esc 关闭")
                                .text_xs()
                                .text_color(ui::muted_fg),
                        ),
                )
                .child(focused_ime_input_field(
                    "quick-note-input",
                    "记一句，只进你的个人时间线…",
                    input_ref,
                    || false,
                    move || store.quick_note_draft.get(),
                    move |v| store.quick_note_draft.set(v.to_owned()),
                    move |_| store.submit_quick_note(),
                ))
                .child(
                    view()
                        .flex_row()
                        .justify_end()
                        .gap_2()
                        .child(quiet_button(
                            "quick-note-cancel",
                            "取消",
                            || false,
                            || false,
                            move || store.close_quick_note(),
                        ))
                        .child(action_button(
                            "quick-note-submit",
                            "记下",
                            true,
                            move || store.quick_note_draft.with(|d| d.trim().is_empty()),
                            move || store.submit_quick_note(),
                        )),
                ),
        )
}

fn toast_overlay(store: AppStore) -> impl IntoElement {
    view()
        .test_id("toast-banner")
        .absolute()
        .top(px(TOAST_TOP))
        .right(px(16.0))
        .z_index(50)
        // Presses go through the toast to what is under it; only its `×` takes them.
        .pointer_events(nsh_core::PointerEvents::BoxNone)
        .max_w(px(420.0))
        .flex_row()
        .items_center()
        .gap_2p5()
        .px_3()
        .py_2()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        .child(status_dot(move || {
            store.read(|app| match app.toast.as_ref().map(|t| t.tone) {
                Some(ToastTone::Positive) => ui::status_online_color(),
                Some(ToastTone::Pending) => ui::status_pending_color(),
                Some(ToastTone::Danger) => ui::status_danger_color(),
                _ => ui::muted_fg(),
            })
        }))
        .child(
            text(move || {
                store.read(|app| {
                    SharedString::from(
                        app.toast
                            .as_ref()
                            .map(|t| t.text.clone())
                            .unwrap_or_default(),
                    )
                })
            })
            .test_id("toast-text")
            .pointer_events(nsh_core::PointerEvents::None)
            .flex_1()
            .min_w(px(0.0))
            .text_xs()
            .text_color(ui::fg),
        )
        .child(icon_button(
            "toast-dismiss-btn",
            Icon::Close,
            "关闭提示",
            || false,
            || false,
            move || store.dismiss_toast(),
        ))
}

/// Toast offset from the window top: just below the 48 pt top bar.
pub(crate) const TOAST_TOP: f32 = 56.0;

/// How often the UI drains the hub link (60 Hz frame cadence; idle polls do no disk I/O or redraw).
const EVENT_PUMP_PERIOD: std::time::Duration = std::time::Duration::from_millis(16);

/// How often the workbench checks whether a presence heartbeat is due.
const PRESENCE_CHECK_PERIOD: std::time::Duration = std::time::Duration::from_secs(1);
/// Re-send the same `viewing_ref` at most this often (DESIGN §触1.1).
const PRESENCE_REFRESH_MS: i64 = 30_000;

/// What the owner is looking at, named the way the hub's push gate names items
/// (`approval:<id>`, `outbox:<id>`, `thread:<lane>`), so it can hold a push for the open item.
fn viewing_ref(app: &DesktopAppState) -> Option<String> {
    match &app.inspector {
        Some(InspectorState::Approval(id)) => return Some(format!("approval:{id}")),
        Some(InspectorState::Outbox(id)) => return Some(format!("outbox:{id}")),
        _ => {}
    }
    match &app.route {
        DesktopRoute::MainChat
        | DesktopRoute::Project {
            mode: ProjectMode::Thread,
            ..
        } => Some(format!("thread:{}", app.active_lane)),
        DesktopRoute::Waiting => app
            .selected_waiting_id
            .as_ref()
            .filter(|id| id.starts_with("approval:") || id.starts_with("outbox:"))
            .cloned(),
        _ => None,
    }
}

/// Last heartbeat that went out: a new one is due when the view changes or the old one ages out.
#[derive(Default)]
struct PresenceThrottle {
    last: Option<(Option<String>, i64)>,
}

impl PresenceThrottle {
    fn due(&self, viewing: &Option<String>, now_ms: i64) -> bool {
        self.last.as_ref().is_none_or(|(prev, at)| {
            prev != viewing || now_ms.saturating_sub(*at) >= PRESENCE_REFRESH_MS
        })
    }

    fn record(&mut self, viewing: Option<String>, now_ms: i64) {
        self.last = Some((viewing, now_ms));
    }
}

fn epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Throttled presence heartbeat: only reads state each check, sends on a view change or every 30 s.
fn install_presence_heartbeat(store: AppStore) {
    let throttle = stored(PresenceThrottle::default());
    set_interval(PRESENCE_CHECK_PERIOD, move || {
        let viewing = store.read_untracked(viewing_ref);
        let now = epoch_ms();
        if throttle.with(|t| t.due(&viewing, now))
            && store.send_presence_heartbeat(viewing.clone())
        {
            throttle.with(|t| t.record(viewing, now));
        }
    });
}

/// Centered keyboard shortcuts reference overlay (`⌘/`), backed by [`DESKTOP_SHORTCUTS`].
fn shortcuts_sheet_overlay(store: AppStore) -> impl IntoElement {
    let is_mac = cfg!(target_os = "macos");
    let categories = ["导航", "对话与输入", "待定夺批卡", "系统"];
    view()
        .test_id("shortcuts-sheet-overlay")
        .absolute()
        .inset(px(0.0))
        .z_index(46)
        .items_center()
        .justify_center()
        .px_6()
        .py_8()
        .child(
            view()
                .test_id("shortcuts-sheet-backdrop")
                .absolute()
                .inset(px(0.0))
                .bg(ui::backdrop_color)
                .role(AccessibilityRole::Button)
                .label("关闭快捷键速查")
                .on_press(move || store.close_shortcuts_sheet()),
        )
        .child(
            view()
                .test_id("shortcuts-sheet-card")
                .w_full()
                .max_w(px(620.0))
                .max_h(px(560.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .shadow_lg()
                .overflow_hidden()
                .on_press(|| {})
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px_4()
                        .h(px(46.0))
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(ui::border_color)
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(
                                    text("快捷键速查")
                                        .test_id("shortcuts-sheet-title")
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ui::fg),
                                )
                                .child(pill_badge(if is_mac { "⌘ /" } else { "Ctrl /" }, false)),
                        )
                        .child(icon_button(
                            "shortcuts-sheet-close-btn",
                            Icon::Close,
                            "关闭（Esc）",
                            || false,
                            || false,
                            move || store.close_shortcuts_sheet(),
                        )),
                )
                .child(
                    scroll()
                        .test_id("shortcuts-sheet-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .child(view().p_4().gap_4().children(categories.into_iter().map(
                            move |cat| {
                                let rows: Vec<_> = DESKTOP_SHORTCUTS
                                    .iter()
                                    .filter(|s| s.category == cat)
                                    .collect();
                                view()
                                    .gap_1p5()
                                    .child(section_label(cat))
                                    .child(view().gap_1().children(rows.into_iter().map(
                                        move |item| {
                                            let keys = if is_mac {
                                                item.keys_mac
                                            } else {
                                                item.keys_other
                                            };
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .gap_3()
                                                .px_2p5()
                                                .py_1p5()
                                                .rounded(px(6.0))
                                                .bg(ui::card_bg)
                                                .border_1()
                                                .border_color(ui::border_color)
                                                .child(
                                                    view()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .gap_0p5()
                                                        .child(
                                                            text(item.action)
                                                                .text_xs()
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(ui::fg),
                                                        )
                                                        .child(
                                                            text(item.note)
                                                                .text_xs()
                                                                .number_of_lines(1)
                                                                .text_color(ui::muted_fg),
                                                        ),
                                                )
                                                .child(
                                                    view()
                                                        .flex_shrink_0()
                                                        .px_2()
                                                        .py_0p5()
                                                        .rounded(px(5.0))
                                                        .border_1()
                                                        .border_color(ui::border_color)
                                                        .bg(ui::surface_bg)
                                                        .child(
                                                            text(keys)
                                                                .text_xs()
                                                                .font_family("ui-monospace")
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(ui::fg),
                                                        ),
                                                )
                                        },
                                    )))
                            },
                        ))),
                ),
        )
}

/// Root workbench view mounted inside the desktop window.
pub(crate) fn workbench(show_demo_controls: bool) -> impl IntoElement {
    let store = AppStore::startup(show_demo_controls);
    provide_context(store);
    let ctl = stored(crate::ui::ctl::CtlServer::start_if_configured());
    // The event pump (#356): inbound frames and write receipts, plus drops and redials on a live link.
    // Each run only drains channels, so it never blocks the UI thread. nsh tasks are detached: this
    // runs until the workbench (its owner) goes away.
    set_interval(EVENT_PUMP_PERIOD, move || {
        store.poll_events();
        ctl.with(|srv| {
            if let Some(s) = srv {
                s.poll(store);
            }
        });
    });
    install_presence_heartbeat(store);

    // Global workbench keyboard shortcuts (`⌘K` / `Ctrl+K` command palette, `Esc` dismiss).
    on_key_with(
        "mod+k",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| store.toggle_command_palette(),
    );
    // `⌘B` (`Ctrl+B`): fold / open the sidebar.
    on_key_with(
        "mod+b",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| store.toggle_sidebar(),
    );
    // `⌘\` (`Ctrl+\`): the right-hand `活页`, as in the v8 prototype.
    on_key_with(
        "mod+\\",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| store.toggle_inspector_shortcut(),
    );
    // `⌘,` (`Ctrl+,`): Settings, back to where you were on the second press.
    on_key_with(
        "mod+,",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| store.toggle_settings(),
    );
    // `⌘J` (`Ctrl+J`): toggle the collapsible bottom embedded PTY terminal drawer.
    on_key_with(
        "mod+j",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| store.toggle_terminal(),
    );
    // `⌘F` (`Ctrl+F`): in-thread transcript search bar when viewing a conversation.
    on_key_with(
        "mod+f",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| {
            if store.read_untracked(DesktopAppState::can_open_transcript_find) {
                store.open_transcript_find();
            }
        },
    );
    // `⌘/` (`Ctrl+/`): centered keyboard shortcuts reference sheet.
    on_key_with(
        "mod+/",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| store.toggle_shortcuts_sheet(),
    );
    // `⌘⇧N` (`Ctrl+Shift+N`): the 3-second 随手记 sheet, from anywhere.
    on_key_with(
        "mod+shift+n",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| {
            if store.quick_note_open.get_untracked() {
                store.close_quick_note();
            } else {
                store.open_quick_note();
            }
        },
    );
    // `⌘Enter` (`Ctrl+Enter`) sends from whichever composer has the focus; in `⌘Enter 发送` mode
    // plain Enter is the field's line break. The 随手记 sheet sits over everything, so it wins.
    on_key_with(
        "mod+enter",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| {
            if store.quick_note_open.get_untracked() {
                store.submit_quick_note();
            } else {
                let _ = ui::composer::submit_focused_field();
            }
        },
    );
    on_key_with(
        "escape",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| {
            let (
                ext_open,
                shortcuts_open,
                cmdk_open,
                create_open,
                modal_open,
                find_open,
                pop_open,
                insp_open,
                term_open,
                in_settings,
            ) = store.read_untracked(|app| {
                (
                    app.external_sessions_open,
                    app.shortcuts_sheet_open,
                    app.command_palette_open,
                    app.create_project_modal.open,
                    app.seat_modal_open,
                    app.transcript_find_open && app.can_open_transcript_find(),
                    app.running_popover_open,
                    app.inspector.is_some(),
                    app.terminal_open,
                    matches!(app.route, DesktopRoute::Settings(_)),
                )
            });
            if store.quick_note_open.get_untracked() {
                store.close_quick_note();
            } else if ext_open {
                store.close_external_sessions_modal();
            } else if shortcuts_open {
                store.close_shortcuts_sheet();
            } else if cmdk_open {
                store.escape_command_palette();
            } else if create_open {
                store.close_create_project_modal();
            } else if modal_open {
                store.close_seat_modal();
            } else if store.dismiss_assist_popovers() {
                // A composer popover (`/`, `@`, `ctx`) was open: that is all `Esc` does.
            } else if find_open {
                store.close_transcript_find();
            } else if pop_open {
                store.toggle_running_popover();
            } else if insp_open {
                store.close_inspector();
            } else if term_open {
                store.close_terminal();
            } else if in_settings {
                store.close_settings();
            }
        },
    );

    install_app_menu(store);
    install_tray(
        move || store.read(|app| app.waiting_count()),
        move || store.read(|app| format_seat_badge(app.session.store.seat.as_ref())),
        move || {
            store.read(|app| {
                if !app.local_update_available {
                    return None;
                }
                let running = app.running_desktop_commit();
                match app.local_update.as_ref() {
                    Some(u) => match u.effective_phase(running) {
                        ut_client::local_updater::LocalUpdatePhase::Ready => {
                            let tag = u
                                .target_sha()
                                .map(ut_client::local_updater::short_sha)
                                .unwrap_or("main");
                            Some(format!("重启以更新至 {tag}"))
                        }
                        ut_client::local_updater::LocalUpdatePhase::Available => {
                            Some(format!("发现新版本（{} 个提交）· 更新", u.behind_count.max(1)))
                        }
                        ut_client::local_updater::LocalUpdatePhase::WaitingIdle => {
                            Some("查看待应用更新…".to_owned())
                        }
                        ut_client::local_updater::LocalUpdatePhase::Building
                        | ut_client::local_updater::LocalUpdatePhase::Checking
                        | ut_client::local_updater::LocalUpdatePhase::Applying => {
                            Some("正在更新 UnTread…".to_owned())
                        }
                        _ => Some("检查 main 更新…".to_owned()),
                    },
                    None => Some("检查 main 更新…".to_owned()),
                }
            })
        },
        move || {
            if store.read_untracked(|app| app.waiting_count() > 0) {
                store.open_waiting();
            } else {
                store.open_today();
            }
        },
        move || store.open_main_chat(),
        move || store.open_settings(SettingsSection::General),
        move || {
            let phase = store.read_untracked(|app| {
                let running = app.running_desktop_commit();
                app.local_update
                    .as_ref()
                    .map(|u| u.effective_phase(running))
            });
            match phase {
                Some(ut_client::local_updater::LocalUpdatePhase::Ready) => {
                    store.apply_local_update(false, false);
                }
                Some(ut_client::local_updater::LocalUpdatePhase::Available) => {
                    store.sync_local_updates();
                }
                Some(
                    ut_client::local_updater::LocalUpdatePhase::WaitingIdle
                    | ut_client::local_updater::LocalUpdatePhase::Building
                    | ut_client::local_updater::LocalUpdatePhase::Applying,
                ) => {
                    store.open_settings(SettingsSection::Diagnostics);
                }
                _ => store.check_local_updates(),
            }
        },
    );
    install_desktop_notifications(store);
    let reopen_win = current_window();
    on_reopen(move || {
        reopen_win.show();
        reopen_win.focus();
    });
    let hotkey_win = current_window();
    let mut last_hotkey_gen = crate::current_hotkey_focus_gen();
    spawn(async move {
        loop {
            last_hotkey_gen = crate::wait_for_hotkey_focus(last_hotkey_gen).await;
            hotkey_win.show();
            hotkey_win.focus();
        }
    });
    attach_probe_hooks();

    view()
        .relative()
        .flex_1()
        .bg(ui::surface_bg)
        .text_color(ui::fg)
        .on_layout(|_: &Bounds<Points>| note_first_layout())
        .child(
            view()
                .flex_1()
                .flex_row()
                .min_h(px(0.0))
                .child(sidebar_column(store))
                .child(main_panel(store)),
        )
        .child(when(
            move || store.read(|app| app.seat_modal_open),
            move || seat_modal_overlay(store),
        ))
        .child(when(
            move || store.read(|app| app.create_project_modal.open),
            move || create_project_modal_overlay(store),
        ))
        .child(when(
            move || store.read(|app| app.command_palette_open),
            move || command_palette_overlay(store),
        ))
        .child(when(
            move || store.read(|app| app.external_sessions_open),
            move || external_sessions_modal(store),
        ))
        .child(when(
            move || store.read(|app| app.shortcuts_sheet_open),
            move || shortcuts_sheet_overlay(store),
        ))
        .child(when(
            move || store.quick_note_open.get(),
            move || quick_note_overlay(store),
        ))
        .child(when(
            move || store.read(|app| app.toast.is_some()),
            move || toast_overlay(store),
        ))
}

#[cfg(test)]
mod unread_ui_tests {
    use nsh_core::element::desktop::window as app_window;
    use nsh_engine::{EngineConfig, Points, Root, Size};
    use nsh_testing::Headless;
    use ut_protocol::api::types::LaneId;

    use super::*;

    #[component]
    fn UnreadDemoApp() -> impl IntoElement {
        app_window().id("main").title("UnTread").content(|| {
            let store =
                AppStore::from_state(ut_client::app_state::DesktopAppState::new_connected_demo());
            store.mutate(|app| {
                let sched = LaneId::from("th_harbor_sched");
                let main_lane = app
                    .session
                    .store
                    .main_thread()
                    .expect("main thread")
                    .id
                    .clone();
                app.open_today();
                let frames_proj = app
                    .session
                    .transport
                    .fake_mut()
                    .unwrap()
                    .hub
                    .emit_simulated_stream(&sched, &["项目线程新回复已就绪。"]);
                let frames_main = app
                    .session
                    .transport
                    .fake_mut()
                    .unwrap()
                    .hub
                    .emit_simulated_stream(&main_lane, &["主对话新回复已就绪。"]);
                app.session
                    .transport
                    .fake_mut()
                    .unwrap()
                    .push_server_frames(frames_proj);
                app.session
                    .transport
                    .fake_mut()
                    .unwrap()
                    .push_server_frames(frames_main);
                app.poll_events();
            });
            provide_context(store);
            view()
                .relative()
                .flex_1()
                .bg(ui::surface_bg)
                .text_color(ui::fg)
                .child(
                    view()
                        .flex_1()
                        .flex_row()
                        .min_h(px(0.0))
                        .child(sidebar_column(store))
                        .child(main_panel(store)),
                )
        })
    }

    #[test]
    fn sidebar_highlights_unread_replies_across_main_project_group_rail_and_clears_on_open()
    -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(1360.0), Points(840.0)),
            ..EngineConfig::new(Root::of::<UnreadDemoApp>())
        })
        .expect("headless start");

        // Unread badges show on `主对话`, top quick-jump button, and project row (even while collapsed).
        app.wait_for("id:nav-main-chat-unread")?;
        app.wait_for("未读 2")?;
        app.wait_for("id:project-unread-proj-harbor-roster")?;
        app.wait_for("id:today-unread-proj-harbor-roster")?;

        // Collapsing the group surfaces the group-level unread badge.
        app.press("id:group-toggle-未分组")?;
        app.wait_for("id:group-unread-未分组")?;
        app.press("id:group-toggle-未分组")?;
        app.wait_for("id:project-unread-proj-harbor-roster")?;

        // Collapsing the whole sidebar surfaces the unread count on the narrow rail.
        app.press("id:sidebar-collapse-btn")?;
        app.wait_for("id:sidebar-rail-unread")?;
        app.press("id:sidebar-rail-unread")?;
        app.wait_for("id:sidebar-pane")?;

        // Quick-jump popover lists unread threads first with `新回复` and jumps directly to read them.
        app.press("id:running-popover-btn")?;
        app.wait_for("id:running-popover")?;
        app.wait_for("id:running-popover >> text:/新回复/")?;
        app.wait_for("id:running-jump-th_harbor_sched")?;

        // Expanding the project shows the thread-level `新` badge before reading it.
        app.press("id:project-expand-proj-harbor-roster")?;
        app.wait_for("id:sidebar-thread-unread-th_harbor_sched")?;

        // Clicking the unread thread opens it and immediately clears project/thread unread badges.
        app.press("id:sidebar-thread-th_harbor_sched")?;
        app.wait_for("id:thread-workbench")?;
        assert!(!app.screen().matches("id:sidebar-thread-unread-th_harbor_sched")?);
        assert!(!app.screen().matches("id:project-unread-proj-harbor-roster")?);
        app.wait_for("未读 1")?;

        // Opening `主对话` clears the remaining unread badge.
        app.press("id:nav-main-chat")?;
        assert!(!app.screen().matches("id:nav-main-chat-unread")?);
        app.wait_for("待复核 1")?;
        Ok(())
    }

    #[test]
    fn sidebar_local_update_banner_popover_and_later_deferral_flow() -> Result<(), String> {
        use ut_client::local_updater::LocalUpdaterClient;

        let dir = tempfile::TempDir::new().expect("tempdir");
        let state_path = dir.path().join("local-update.json");
        let marker_path = dir.path().join("invoked.txt");
        let stub_script = dir.path().join("stub-updater.sh");
        std::fs::write(
            &stub_script,
            format!("#!/usr/bin/env bash\necho \"$*\" >> '{}'\n", marker_path.display()),
        )
        .expect("write stub script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = std::fs::metadata(&stub_script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&stub_script, perms).unwrap();
        }
        let json = format!(
            r#"{{"schema_version":1,"branch":"main","phase":"ready","updater_script":"{}","current_sha":"1111aaaa1111aaaa","remote_sha":"b282d139b282d139","staged_sha":"b282d139b282d139","behind_count":2,"commits":[{{"sha":"b282d139b282d139","short_sha":"b282d139","subject":"fix(v030): demo main update"}}],"affected_components":["ut-app"],"pending_components":["ut-app"]}}"#,
            stub_script.to_string_lossy().replace('\\', "\\\\")
        );
        std::fs::write(&state_path, json).unwrap();

        static TEST_STATE: std::sync::Mutex<Option<(std::path::PathBuf, std::path::PathBuf)>> =
            std::sync::Mutex::new(None);
        *TEST_STATE.lock().unwrap() = Some((state_path.clone(), stub_script.clone()));

        #[component]
        fn LocalUpdateDemoApp() -> impl IntoElement {
            app_window().id("main").title("UnTread").content(|| {
                let (sp, sc) = TEST_STATE.lock().unwrap().clone().unwrap();
                let mut state = ut_client::app_state::DesktopAppState::new_connected_demo();
                state.set_local_updater_for_tests(LocalUpdaterClient::new_for_paths(
                    sp,
                    Some(sc),
                    "1111aaaa1111aaaa",
                ));
                let store = AppStore::from_state(state);
                provide_context(store);
                view()
                    .relative()
                    .flex_1()
                    .bg(ui::surface_bg)
                    .text_color(ui::fg)
                    .child(
                        view()
                            .flex_1()
                            .flex_row()
                            .min_h(px(0.0))
                            .child(sidebar_column(store))
                            .child(main_panel(store)),
                    )
            })
        }

        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(1360.0), Points(840.0)),
            ..EngineConfig::new(Root::of::<LocalUpdateDemoApp>())
        })
        .expect("headless start");

        // Banner renders quietly at the bottom of the sidebar.
        app.wait_for("id:sidebar-update-banner")?;
        app.wait_for("新版本 b282d139 已就绪")?;

        // Clicking opens the T3 Code-style details popover with commit subject & node reassurance.
        app.press("id:sidebar-update-banner")?;
        app.wait_for("id:sidebar-update-popover")?;
        app.wait_for("fix(v030): demo main update")?;
        app.wait_for("id:sidebar-update-primary-btn")?;

        // Clicking Settings inside popover jumps straight to Diagnostics & Auto-Update card.
        app.press("id:sidebar-update-settings-btn")?;
        app.wait_for("id:settings-local-update-card")?;
        app.wait_for("id:settings-update-commits")?;

        // Clicking "稍后" hides the sidebar banner for this SHA while keeping Settings card accessible.
        app.press("id:sidebar-update-banner")?;
        app.wait_for("id:sidebar-update-later-btn")?;
        app.press("id:sidebar-update-later-btn")?;
        assert!(!app.screen().matches("id:sidebar-update-banner")?);

        // Triggering "重启以应用更新" from Settings invokes the stub updater script with `--apply --detached`.
        app.press("id:settings-update-apply-btn")?;
        for _ in 0..30 {
            if marker_path.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let logged = std::fs::read_to_string(&marker_path)
            .map_err(|e| format!("expected stub updater invocation: {e}"))?;
        assert!(
            logged.contains("--apply --detached"),
            "unexpected args: {logged}"
        );
        Ok(())
    }
}

#[cfg(test)]
mod presence_tests {
    use super::{PRESENCE_REFRESH_MS, PresenceThrottle};

    #[test]
    fn heartbeat_is_due_on_first_view_change_or_after_the_refresh_window() {
        let mut t = PresenceThrottle::default();
        let thread = Some("thread:lane_a".to_owned());
        assert!(t.due(&thread, 0));
        t.record(thread.clone(), 0);
        // Same view inside the window: quiet.
        assert!(!t.due(&thread, 1_000));
        assert!(!t.due(&thread, PRESENCE_REFRESH_MS - 1));
        // A new view goes out at once, the same one again after the window.
        assert!(t.due(&Some("approval:ap_1".to_owned()), 1_000));
        assert!(t.due(&None, 1_000));
        assert!(t.due(&thread, PRESENCE_REFRESH_MS));
    }
}
