//! Pairing, OS keychain identity, connected devices, and G5 connection status view (12 §5.1, G5).

use nsh_core::{platform::Os, prelude::*};
use ut_client::platform::GlobalHotkeySpec;
use ut_protocol::api::types::DeviceRole;
use ut_protocol::api::views::DeviceView;

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{action_button, pill_badge, section_label, text_field},
};

/// Renders the Pairing, Keychain & Devices management page.
pub(crate) fn pairing_view(store: AppStore) -> impl IntoElement {
    pairing_panel(store, false)
}

/// The page body; `embedded` drops the page title for the `席位 · 配对 · 规则` modal's tab.
pub(crate) fn pairing_panel(store: AppStore, embedded: bool) -> impl IntoElement {
    let devices = computed(move || {
        store.read(|app| {
            app.session
                .store
                .devices
                .values()
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let hotkey_label = GlobalHotkeySpec::default_toggle().label;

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

                            text("配对 · 钥匙串 · 连接")

                                .test_id("route-title")

                                .text_xl()

                                .font_weight(FontWeight::BOLD)

                                .text_color(ui::fg)

                        },

                    ))
                    .child(pill_badge(
                        move || SharedString::from(store.read(|app| app.connection_status_label())),
                        true,
                    )),
            )
            // Demo mode transparency banner (never claim mock keys live in OS keychain)
            .child(when(
                move || store.read(|app| app.is_demo_mode),
                || {
                    view()
                        .p_3()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::card_bg)
                        .child(
                            text("演示模式：当前连接本机内存假主，配对私钥存于内存模拟存储，未写入系统钥匙串")
                                .test_id("pairing-demo-banner")
                                .text_sm()
                                .text_color(ui::muted_fg),
                        )
                },
            ))
            // G5 WrongHub / Refusal banner (never silently switches hubs)
            .child(when(
                move || store.read(|app| app.is_connection_refused()),
                move || {
                    view()
                        .p_4()
                        .gap_2()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::card_bg)
                        .child(
                            text("连接已拦截：目标主端与本机已配对主端不一致")
                                .test_id("g5-refusal-title")
                                .text_base()
                                .font_weight(FontWeight::BOLD)
                                .text_color(ui::fg),
                        )
                        .child(
                            text(move || {
                                SharedString::from(
                                    store.read(|app| app.refusal_message()).unwrap_or_default(),
                                )
                            })
                            .test_id("g5-refusal-message")
                            .text_sm()
                            .text_color(ui::fg),
                        )
                },
            ))
            // Feedback notice
            .child(when(
                move || store.read(|app| app.notice.is_some()),
                move || {
                    view()
                        .p_3()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::card_bg)
                        .child(
                            text(move || {
                                store.read(|app| {
                                    SharedString::from(app.notice.clone().unwrap_or_default())
                                })
                            })
                            .test_id("pairing-notice")
                            .text_sm()
                            .text_color(ui::fg),
                        )
                },
            ))
            // Connection & OS Keychain summary
            .child(
                view()
                    .p_4()
                    .gap_2()
                    .rounded(ui::radius)
                    .border_1()
                    .border_color(ui::border_color)
                    .bg(ui::card_bg)
                    .child(section_label("本机身份与主端连接"))
                    .child(
                        text(move || {
                            store.read(|app| {
                                if app.is_unpaired() {
                                    SharedString::from("当前未配对主端，请粘贴配对链接完成连接")
                                } else {
                                    SharedString::from(format!(
                                        "主标识：{} · 地址：{}",
                                        app.session.store.hub_id,
                                        app.session.connection.profile().endpoint.url()
                                    ))
                                }
                            })
                        })
                        .test_id("pairing-hub-info")
                        .text_base()
                        .text_color(ui::fg),
                    )
                    .child(
                        text(move || {
                            let is_mobile = cfg!(target_os = "android") || os() == Os::Android;
                            store.read(|app| {
                                if is_mobile {
                                    SharedString::from(format!(
                                        "私钥存储：{}（私钥不离开设备）",
                                        app.keystore_label()
                                    ))
                                } else {
                                    SharedString::from(format!(
                                        "私钥存储：{}（私钥不离开设备） · 全局快捷键：{hotkey_label}",
                                        app.keystore_label()
                                    ))
                                }
                            })
                        })
                        .test_id("pairing-keystore-info")
                        .text_sm()
                        .text_color(ui::muted_fg),
                    )
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .gap_2()
                            .child(action_button(
                                "pair-invite-btn",
                                "生成一次性邀请链接",
                                false,
                                move || store.read(|app| app.is_unpaired()),
                                move || store.generate_pair_invite(),
                            ))
                            .child(when(
                                move || store.read(|app| app.show_demo_controls),
                                move || {
                                    action_button(
                                        "sim-wrong-hub-btn",
                                        "模拟主端不匹配",
                                        false,
                                        || false,
                                        move || store.simulate_wrong_hub_refusal(),
                                    )
                                },
                            ))
                            .child(action_button(
                                "unpair-btn",
                                "解除本机配对",
                                false,
                                move || {
                                    store.read(|app| {
                                        app.is_unpaired() && !app.has_pending_unpair_cleanup()
                                    })
                                },
                                move || store.unpair_current_hub(),
                            )),
                    )
                    .child(when(
                        move || store.read(|app| app.generated_invite_link.is_some()),
                        move || {
                            view()
                                .p_3()
                                .rounded(ui::radius)
                                .bg(ui::surface_bg)
                                .border_1()
                                .border_color(ui::border_color)
                                .child(
                                    text(move || {
                                        store.read(|app| {
                                            SharedString::from(format!(
                                                "一次性配对链接（仅显示一次）：{}",
                                                app.generated_invite_link.as_ref().map_or("", |l| l.0.as_str())
                                            ))
                                        })
                                    })
                                    .test_id("generated-invite-text")
                                    .text_xs()
                                    .text_color(ui::fg),
                                )
                        },
                    )),
            )
            // Pair new hub by pasting invite link
            .child(
                view()
                    .p_4()
                    .gap_3()
                    .rounded(ui::radius)
                    .border_1()
                    .border_color(ui::border_color)
                    .bg(ui::card_bg)
                    .child(section_label("粘贴配对链接"))
                    .child(text_field(
                        "pair-link-input",
                        "untread://pair?hub=...&relay=...&pub=...#<secret>",
                        false,
                        move || store.read(|app| app.pairing_link_input.to_string()),
                        move |v| store.set_pairing_link_input(v.to_owned()),
                    ))
                    .child(text_field(
                        "pair-device-name-input",
                        "本机设备名称（如 我的 MacBook）",
                        false,
                        move || store.read(|app| app.pairing_device_name.clone()),
                        move |v| store.set_pairing_device_name(v.to_owned()),
                    ))
                    .child(action_button(
                        "pair-submit-btn",
                        "生成设备密钥并配对",
                        true,
                        move || store.read(|app| app.pairing_link_input.trim().is_empty()),
                        move || store.submit_pairing_link(),
                    )),
            )
            // Paired devices list
            .child(section_label("已配对设备"))
            .child(view().gap_2().child(each(
                devices,
                |d: &DeviceView| d.id.0.clone(),
                move |dev, _| {
                    let dev_id = dev.get_untracked().id;
                    let rm_id = format!("device-remove-{}", dev_id.0);
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .p_4()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::card_bg)
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap_1()
                                .child(
                                    text(move || dev.with(|d| SharedString::from(d.name.clone())))
                                        .number_of_lines(1)
                                        .text_base()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ui::fg),
                                )
                                .child(
                                    text(move || {
                                        dev.with(|d| {
                                            let role = match d.role {
                                                DeviceRole::Client => "客户端",
                                                DeviceRole::Node => "节点",
                                            };
                                            SharedString::from(format!(
                                                "{role} · {} · {}",
                                                d.platform, d.id
                                            ))
                                        })
                                    })
                                    .text_xs()
                                    .text_color(ui::muted_fg),
                                ),
                        )
                        .child(action_button(
                            &rm_id,
                            "吊销",
                            false,
                            || false,
                            move || store.remove_device(dev_id.clone()),
                        ))
                },
            ))),
        ),
    )
}
