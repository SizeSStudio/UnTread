//! Global seat status, nodes health, and component probes view (`seat-state-machine.md` S11, 12 §5.1).

use nsh_core::{platform::Os, prelude::*};
use ut_client::app_state::{
    format_component_state, format_seat_badge, format_seat_phase, format_seat_wait,
};
use ut_protocol::api::types::AgentSlot;
use ut_protocol::api::views::{ComponentStatus, NodeView, SeatPhase};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{action_button, pill_badge, section_label, segmented_control},
};

/// `max_parallel` presets for a node card (sessions it may run at once).
const MAX_PARALLEL_CHOICES: [(&str, &str); 5] =
    [("1", "1"), ("2", "2"), ("4", "4"), ("6", "6"), ("8", "8")];
/// `seat_rank` presets: lower wins the seat; `none` keeps the node out of seat election.
const SEAT_RANK_CHOICES: [(&str, &str); 4] = [
    ("0", "主优先 (0)"),
    ("1", "备选 (1)"),
    ("2", "次备 (2)"),
    (SEAT_RANK_NONE, "不参与"),
];
const SEAT_RANK_NONE: &str = "none";

fn max_parallel_id(value: Option<u32>) -> &'static str {
    match value {
        Some(1) => "1",
        Some(2) => "2",
        Some(4) => "4",
        Some(6) => "6",
        Some(8) => "8",
        _ => "",
    }
}

fn seat_rank_id(value: Option<u32>) -> &'static str {
    match value {
        Some(0) => "0",
        Some(1) => "1",
        Some(2) => "2",
        None => SEAT_RANK_NONE,
        _ => "",
    }
}

fn node_slug(device: &str) -> String {
    device
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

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
                        move |node, _| {
                            view()
                                .p_4()
                                .gap_1()
                                .rounded(ui::radius)
                                .border_1()
                                .border_color(ui::border_color)
                                .bg(ui::card_bg)
                                .overflow_hidden()
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            text(move || {
                                                node.with(|n| SharedString::from(n.name.clone()))
                                            })
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .number_of_lines(1)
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
                                .child(node_controls(store, node))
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

/// Inline `并发上限` / `席位优先级` for one node card. `NodeSettings` writes both fields as a whole,
/// so each change sends the other field's current value along.
fn node_controls(store: AppStore, node: ReadSignal<NodeView>) -> impl IntoElement {
    // Rows are keyed by device id, which never changes for the card.
    let slug = node.with_untracked(|n| node_slug(&n.device_id.0));
    let saving =
        move || store.read(|app| node.with(|n| app.node_settings_saving.contains(&n.device_id)));
    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    view()
        .test_id(&format!("node-settings-{slug}"))
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .style_when(is_mobile, |s| s.gap_3())
        .style_when(!is_mobile, |s| s.gap_4())
        .pt_2()
        .child(labelled(
            "并发上限",
            segmented_control(
                &format!("node-max-parallel-{slug}"),
                MAX_PARALLEL_CHOICES.to_vec(),
                move || node.with(|n| max_parallel_id(n.max_parallel)),
                move |id| {
                    if let Ok(max) = id.parse::<u32>() {
                        let (device, rank) =
                            node.with_untracked(|n| (n.device_id.clone(), n.seat_rank));
                        store.update_node_settings(device, Some(max), rank);
                    }
                },
            ),
        ))
        .child(labelled(
            "席位优先级",
            segmented_control(
                &format!("node-seat-rank-{slug}"),
                SEAT_RANK_CHOICES.to_vec(),
                move || node.with(|n| seat_rank_id(n.seat_rank)),
                move |id| {
                    let rank = if id == SEAT_RANK_NONE {
                        None
                    } else {
                        id.parse::<u32>().ok()
                    };
                    let (device, max) =
                        node.with_untracked(|n| (n.device_id.clone(), n.max_parallel));
                    store.update_node_settings(device, max, rank);
                },
            ),
        ))
        .child(when(saving, {
            let slug = slug.clone();
            move || {
                view()
                    .test_id(&format!("node-saving-{slug}"))
                    .child(pill_badge("保存中…", false))
            }
        }))
}

fn labelled<C: IntoElement>(label: &'static str, control: C) -> impl IntoElement + use<C> {
    let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
    view()
        .max_w(relative(1.0))
        .min_w(px(0.0))
        // Stack label above wide segmented controls on narrow phones so 4-option trays stay inside cards.
        .style_when(is_mobile, |s| s.w_full().gap_1p5())
        .style_when(!is_mobile, |s| {
            s.flex_row().flex_wrap().items_center().gap_2()
        })
        .child(text(label).text_xs().text_color(ui::muted_fg))
        .child(control)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_presets_round_trip_and_off_preset_values_light_nothing() {
        assert_eq!(max_parallel_id(Some(4)), "4");
        assert_eq!(max_parallel_id(Some(3)), "");
        assert_eq!(max_parallel_id(None), "");
        assert_eq!(seat_rank_id(None), SEAT_RANK_NONE);
        assert_eq!(seat_rank_id(Some(0)), "0");
        assert_eq!(seat_rank_id(Some(7)), "");
        assert_eq!(node_slug("node:mac main"), "node-mac-main");
    }
}
