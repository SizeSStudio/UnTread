//! Root desktop workbench shell assembling the sidebar rail, routed center workspace, on-demand
//! right-hand contextual `活页` (Inspector), `⌘K` command palette, and single-slot toast (12 §5.1, D26).

use nsh_core::{element::desktop::current_window, keymap::When, prelude::*};
use ut_client::app_state::{
    DesktopRoute, KB_SEARCH_MIN_CHARS, PaletteItem, PaletteTarget, ToastTone, format_seat_badge,
};
use ut_protocol::api::views::KbHitView;

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        clickable_row, empty_state, eyebrow_text, ime_input_field, pill_badge, quiet_button,
        section_label, status_dot,
    },
    dock::{PANEL_MAIN, PANEL_SIDEBAR, initial_workbench_layout, workspace_dock},
    probe::{attach_probe_hooks, note_first_layout},
    tray::install_tray,
};
use crate::views::{
    inspector::inspector_panel, main_chat::main_chat_view, pairing::pairing_view,
    project::project_workbench_view, seat::seat_view, sidebar::sidebar_view, today::today_view,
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

    view()
        .test_id("main-stage")
        .flex_1()
        .flex_row()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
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
                )),
        )
        .child(when(
            move || inspector_open.get(),
            move || inspector_panel(store),
        ))
        .into_element()
}

/// Live `ut-kb` section of `⌘K` (read-only hits; selecting one opens it in the `活页`).
fn kb_palette_section(store: AppStore) -> impl IntoElement {
    let hits = computed(move || {
        store.read(|app| {
            app.kb_search_reply
                .as_ref()
                .map(|r| r.hits.clone())
                .unwrap_or_default()
        })
    });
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
                            (Some(r), _) => format!("{} · {}", r.source, r.freshness),
                            (None, Some(o)) => format!("{} · {}", o.engine, o.freshness),
                            (None, None) => "ut-kb".to_owned(),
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
            |h: &KbHitView| format!("{}#{}", h.artifact_id, h.heading),
            move |hit, _| {
                let tid = format!(
                    "cmdk-kb-{}",
                    sanitize_cmdk_id(&hit.get_untracked().artifact_id)
                );
                clickable_row(
                    &tid,
                    || false,
                    move || store.select_palette_item(PaletteTarget::KbHit(hit.get_untracked())),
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
                                    text(move || hit.with(|h| SharedString::from(h.title.clone())))
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .number_of_lines(1)
                                        .text_color(ui::fg),
                                )
                                .child(pill_badge(
                                    move || hit.with(|h| SharedString::from(h.domain.clone())),
                                    false,
                                )),
                        )
                        .child(
                            text(move || {
                                hit.with(|h| {
                                    SharedString::from(format!("§ {} · {}", h.heading, h.snippet))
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

    view()
        .test_id("cmdk-overlay")
        .absolute()
        .inset(px(0.0))
        .z_index(40)
        .bg(ui::backdrop_color)
        .items_center()
        .pt(px(88.0))
        .px_4()
        .child(
            view()
                .w_full()
                .max_w(px(560.0))
                .max_h(px(460.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::surface_bg)
                .overflow_hidden()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2p5()
                        .border_b_1()
                        .border_color(ui::border_color)
                        .child(ime_input_field(
                            "cmdk-input",
                            "搜索项目、线程、待定夺，或知识库…",
                            || false,
                            move || store.read(|app| app.command_palette_query.clone()),
                            move |v| store.set_command_palette_query(v.to_owned()),
                            move |_| {
                                let first = results
                                    .with_untracked(|list| list.first().map(|i| i.target.clone()))
                                    .or_else(|| {
                                        store.read_untracked(|app| {
                                            app.kb_search_reply
                                                .as_ref()
                                                .and_then(|r| r.hits.first().cloned())
                                                .map(PaletteTarget::KbHit)
                                        })
                                    });
                                if let Some(first) = first {
                                    store.select_palette_item(first);
                                }
                            },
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
                    scroll().flex_1().child(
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
                                move |item_sig, _| {
                                    let item_init = item_sig.get_untracked();
                                    let tid =
                                        format!("cmdk-item-{}", sanitize_cmdk_id(&item_init.id));
                                    let target = item_init.target;
                                    let category = item_init.category;
                                    clickable_row(
                                        &tid,
                                        || false,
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
                                                                SharedString::from(i.title.clone())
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
                            text("Enter 直达首项 · Esc 清空 / 关闭 · 输入 2 字起搜知识库")
                                .text_xs()
                                .text_color(ui::muted_fg),
                        )
                        .child(text("UnTread").text_xs().text_color(ui::muted_fg)),
                ),
        )
}

fn toast_overlay(store: AppStore) -> impl IntoElement {
    view()
        .test_id("toast-banner")
        .absolute()
        .bottom(px(16.0))
        .right(px(16.0))
        .z_index(50)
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
            .flex_1()
            .min_w(px(0.0))
            .text_xs()
            .text_color(ui::fg),
        )
        .child(quiet_button(
            "toast-dismiss-btn",
            "×",
            || false,
            || false,
            move || store.dismiss_toast(),
        ))
}

/// How often the UI drains the hub link.
const EVENT_PUMP_PERIOD: std::time::Duration = std::time::Duration::from_millis(50);

/// Root workbench view mounted inside the desktop window.
pub(crate) fn workbench(show_demo_controls: bool) -> impl IntoElement {
    let store = AppStore::startup(show_demo_controls);
    let dock_layout = signal(initial_workbench_layout());
    // The event pump (#356): inbound frames and write receipts, plus drops and redials on a live link.
    // Each run only drains channels, so it never blocks the UI thread. nsh tasks are detached: this
    // runs until the workbench (its owner) goes away.
    set_interval(EVENT_PUMP_PERIOD, move || store.poll_events());

    // Global workbench keyboard shortcuts (`⌘K` / `Ctrl+K` command palette, `Esc` dismiss).
    on_key_with(
        "mod+k",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| store.toggle_command_palette(),
    );
    on_key_with(
        "escape",
        KeyOptions {
            when: When::Always,
            ..Default::default()
        },
        move |_| {
            let (cmdk_open, pop_open, insp_open) = store.read_untracked(|app| {
                (
                    app.command_palette_open,
                    app.running_popover_open,
                    app.inspector.is_some(),
                )
            });
            if cmdk_open {
                store.escape_command_palette();
            } else if pop_open {
                store.toggle_running_popover();
            } else if insp_open {
                store.close_inspector();
            }
        },
    );

    install_tray(
        move || store.read(|app| app.waiting_count()),
        move || store.read(|app| format_seat_badge(app.session.store.seat.as_ref())),
        move || store.open_today(),
        move || store.open_main_chat(),
    );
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
        .child(workspace_dock(
            dock_layout,
            move |panel_id| match panel_id {
                PANEL_SIDEBAR => sidebar_view(store),
                PANEL_MAIN => main_panel(store),
                _ => view().flex_1().into_element(),
            },
        ))
        .child(when(
            move || store.read(|app| app.command_palette_open),
            move || command_palette_overlay(store),
        ))
        .child(when(
            move || store.read(|app| app.toast.is_some()),
            move || toast_overlay(store),
        ))
}
