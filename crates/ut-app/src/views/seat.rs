//! Global seat status, nodes health, and component probes view (`seat-state-machine.md` S11, 12 §5.1).

use nsh_core::prelude::*;
use ut_client::app_state::{
    format_component_state, format_seat_badge, format_seat_phase, format_seat_wait,
};
use ut_protocol::api::types::AgentSlot;
use ut_protocol::api::views::{ComponentStatus, NodeView, SeatPhase};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{action_button, pill_badge, section_label},
};

/// Renders the global seat & node status page.
pub(crate) fn seat_view(store: AppStore) -> impl IntoElement {
    seat_panel(store, false)
}

/// The page body; `embedded` drops the page title for the `席位 · 配对 · 规则` modal's tab.
pub(crate) fn seat_panel(store: AppStore, embedded: bool) -> impl IntoElement {
    let nodes = computed(move || {
        store.read(|app| {
            app.session
                .store
                .nodes
                .values()
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let components = computed(move || {
        store.read(|app| {
            app.session
                .store
                .hub_status
                .as_ref()
                .map(|s| s.components.clone())
                .unwrap_or_default()
        })
    });
    let mac_only_files = computed(move || {
        store.read(|app| {
            app.session
                .store
                .seat
                .as_ref()
                .map(|s| s.waiting_on_preferred.clone())
                .unwrap_or_default()
        })
    });

    scroll().flex_1().bg(ui::surface_bg).child(
        view()
            .w_full()
            .items_center()
            .px(move || if embedded { px(20.0) } else { px(24.0) })
            .py(move || if embedded { px(16.0) } else { px(24.0) })
            .child(
                view()
                    .w_full()
                    .max_w(px(840.0))
                    .gap_4()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap_2()
                            .child(when(
                                move || !embedded,
                                || {
                                    text("席位与节点状态")
                                        .test_id("route-title")
                                        .text_xl()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(ui::fg)
                                },
                            ))
                            .child(when(
                                move || store.read(|app| app.show_demo_controls),
                                move || {
                                    view()
                                        .flex_row()
                                        .gap_2()
                                        .child(action_button(
                                            "sim-seat-fallback",
                                            "模拟切 VPS 兜底",
                                            false,
                                            || false,
                                            move || store.simulate_seat_fallback(),
                                        ))
                                        .child(action_button(
                                            "sim-seat-blocked",
                                            "模拟席位受阻",
                                            false,
                                            || false,
                                            move || store.simulate_seat_blocked(),
                                        ))
                                        .child(action_button(
                                            "sim-seat-primary",
                                            "恢复 Mac 主席位",
                                            true,
                                            || false,
                                            move || store.simulate_seat_restore_primary(),
                                        ))
                                },
                            )),
                    )
                    // Primary Seat Overview Card
                    .child(
                        view()
                            .p_5()
                            .gap_3()
                            .rounded(ui::radius)
                            .border_1()
                            .border_color(ui::border_color)
                            .bg(ui::card_bg)
                            .child(
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        text(move || {
                                            store.read(|app| {
                                                SharedString::from(format_seat_badge(
                                                    app.session.store.seat.as_ref(),
                                                ))
                                            })
                                        })
                                        .test_id("seat-headline")
                                        .text_lg()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(ui::fg),
                                    )
                                    .child(pill_badge(
                                        move || {
                                            store.read(|app| {
                                                let Some(s) = &app.session.store.seat else {
                                                    return SharedString::from("未知");
                                                };
                                                let slot = match s.slot {
                                                    AgentSlot::Primary => "主席位",
                                                    AgentSlot::Fallback => "兜底期",
                                                };
                                                // The epoch is a hub-internal fencing counter, not
                                                // something the user acts on.
                                                SharedString::from(format!(
                                                    "{slot} · {}",
                                                    format_seat_phase(s.phase),
                                                ))
                                            })
                                        },
                                        true,
                                    )),
                            )
                            .child(
                                text(move || {
                                    store.read(|app| {
                                        let Some(s) = &app.session.store.seat else {
                                            return SharedString::default();
                                        };
                                        let pref = if s.on_preferred {
                                            "当前在首选机器（Mac）"
                                        } else {
                                            "当前不在首选机器（由兜底节点接管）"
                                        };
                                        let blocked = if s.phase == SeatPhase::Blocked {
                                            let waits: Vec<&str> = s
                                                .blocked_on
                                                .iter()
                                                .copied()
                                                .map(format_seat_wait)
                                                .collect();
                                            format!(" · 等待：{}（主对话只读）", waits.join(" / "))
                                        } else {
                                            String::new()
                                        };
                                        SharedString::from(format!("{pref}{blocked}"))
                                    })
                                })
                                .test_id("seat-detail-line")
                                .text_base()
                                .text_color(ui::fg),
                            )
                            .child(when(
                                move || mac_only_files.with(|list| !list.is_empty()),
                                move || {
                                    view()
                                        .p_3()
                                        .gap_1()
                                        .rounded(ui::radius)
                                        .bg(ui::surface_bg)
                                        .border_1()
                                        .border_color(ui::border_color)
                                        .child(section_label(
                                            "等 Mac（只在 Mac 本机、不在 git 里的文件）",
                                        ))
                                        .child(each(
                                            mac_only_files,
                                            |f: &String| f.clone(),
                                            |f, _| {
                                                text(move || {
                                                    f.with(|p| SharedString::from(format!("· {p}")))
                                                })
                                                .text_sm()
                                                .text_color(ui::fg)
                                            },
                                        ))
                                },
                            )),
                    )
                    // Nodes
                    .child(section_label("在线节点"))
                    .child(view().gap_2().child(each(
                        nodes,
                        |n: &NodeView| n.device_id.0.clone(),
                        |node, _| {
                            view()
                                .p_4()
                                .gap_1()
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
                                                node.with(|n| SharedString::from(n.name.clone()))
                                            })
                                            .text_base()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ui::fg),
                                        )
                                        .child(pill_badge(
                                            move || {
                                                node.with(|n| {
                                                    let online =
                                                        if n.online { "在线" } else { "离线" };
                                                    let rank = n
                                                        .seat_rank
                                                        .map(|r| format!("优先级 {r}"))
                                                        .unwrap_or_else(|| "不接席位".to_owned());
                                                    SharedString::from(format!("{online} · {rank}"))
                                                })
                                            },
                                            false,
                                        )),
                                )
                                .child(
                                    text(move || {
                                        node.with(|n| {
                                            let agents: Vec<String> = n
                                                .agents
                                                .iter()
                                                .map(|a| {
                                                    let ver = a.version.as_deref().unwrap_or("-");
                                                    format!("{} ({ver})", a.agent)
                                                })
                                                .collect();
                                            // Busy vs warm: a warm session is open and idle, waiting
                                            // for the first message after a restart.
                                            let warm = if n.warm_sessions > 0 {
                                                format!(" · 预热 {}", n.warm_sessions)
                                            } else {
                                                String::new()
                                            };
                                            SharedString::from(format!(
                                                "会话 {}/{}{warm} · {}",
                                                n.running_sessions,
                                                n.max_parallel
                                                    .map(|m| m.to_string())
                                                    .unwrap_or_else(|| "不限".to_owned()),
                                                agents.join(" / ")
                                            ))
                                        })
                                    })
                                    .text_sm()
                                    .text_color(ui::muted_fg),
                                )
                        },
                    )))
                    // Component health lights
                    .child(section_label("组件运行状态"))
                    .child(view().flex_row().flex_wrap().gap_2().child(each(
                        components,
                        |c: &ComponentStatus| c.name.clone(),
                        |comp, _| {
                            pill_badge(
                                move || {
                                    comp.with(|c| {
                                        let st = format_component_state(c.state);
                                        let ver = c.version.as_deref().unwrap_or("");
                                        if ver.is_empty() {
                                            SharedString::from(format!("{} · {st}", c.name))
                                        } else {
                                            SharedString::from(format!("{} {ver} · {st}", c.name))
                                        }
                                    })
                                },
                                false,
                            )
                        },
                    ))),
            ),
    )
}
