//! High-fidelity Feishu Card 2.0 WYSIWYG preview & in-place editor for the outbox `活页` inspector
//! (Issue #483).
//!
//! Renders the exact same structural order and semantics that `ut-hub::outbox::transport::feishu_card_payload`
//! sends over Feishu OpenAPI (`schema: "2.0"`):
//! 1. Colored theme header band (`template` tone, title, subtitle, pill tag)
//! 2. Controlled `@mention` confirmation strip (blue `@人名` capsules; hard warning on `@all`)
//! 3. Multi-column metrics strip (`metrics`)
//! 4. 2-column key-value fields with real Markdown rendering (`fields`)
//! 5. Primary Markdown body (`body`, never dropped!)
//! 6. Grouped Markdown sections with optional tinted callout surfaces (`sections`)
//! 7. Action buttons with `open_url` links (`actions`)
//! 8. Muted footer notation (`note`)

use nsh_core::prelude::*;
use ut_protocol::api::types::OutboxId;
use ut_protocol::api::views::{
    FeishuCardAction, FeishuCardField, FeishuCardMetric, FeishuCardSection, FeishuCardSpec,
};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        action_button, chip_button, ime_input_field, quiet_button, section_label, text_field,
    },
    markdown::streaming_markdown_view,
};

const TONE_PRESETS: &[(&str, &str)] = &[
    ("blue", "蓝"),
    ("wathet", "浅蓝"),
    ("turquoise", "青绿"),
    ("green", "绿"),
    ("orange", "橙"),
    ("red", "红"),
    ("purple", "紫"),
    ("grey", "灰"),
];

fn normalize_tone(tone: Option<&str>) -> &'static str {
    match tone
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("blue" | "info") => "blue",
        Some("wathet" | "sky" | "cyan") => "wathet",
        Some("turquoise" | "teal") => "turquoise",
        Some("green" | "success" | "ok") => "green",
        Some("yellow") => "yellow",
        Some("orange" | "amber" | "warn" | "warning") => "orange",
        Some("red" | "danger" | "error" | "carmine" | "rose") => "red",
        Some("violet" | "purple" | "indigo") => "purple",
        Some("grey" | "gray" | "neutral") => "grey",
        _ => "blue",
    }
}

fn header_banner_bg(tone: Option<&str>) -> AdaptiveColor {
    match normalize_tone(tone) {
        "blue" => AdaptiveColor::rgb(0x1456F0, 0x1D4ED8),
        "wathet" => AdaptiveColor::rgb(0x2B7EF6, 0x2563EB),
        "turquoise" => AdaptiveColor::rgb(0x0E9F87, 0x0D9488),
        "green" => AdaptiveColor::rgb(0x1F9D55, 0x15803D),
        "yellow" => AdaptiveColor::rgb(0xC2820A, 0xB45309),
        "orange" => AdaptiveColor::rgb(0xDE7802, 0xC2410C),
        "red" => AdaptiveColor::rgb(0xD83931, 0xB91C1C),
        "purple" => AdaptiveColor::rgb(0x6425D0, 0x6D28D9),
        "grey" => AdaptiveColor::rgb(0x5B6574, 0x4B5563),
        _ => AdaptiveColor::rgb(0x1456F0, 0x1D4ED8),
    }
}

fn header_ink() -> AdaptiveColor {
    AdaptiveColor::rgb(0xFFFFFF, 0xFFFFFF)
}

fn header_subtitle_ink() -> AdaptiveColor {
    AdaptiveColor::rgb(0xFFFFFF, 0xFFFFFF).opacity(0.84)
}

fn header_tag_bg() -> AdaptiveColor {
    AdaptiveColor::rgb(0xFFFFFF, 0xFFFFFF).opacity(0.20)
}

fn feishu_mention_bg() -> AdaptiveColor {
    AdaptiveColor::rgb(0xE8F3FF, 0x1E3A5F)
}

fn feishu_mention_fg() -> AdaptiveColor {
    AdaptiveColor::rgb(0x1456F0, 0x7AB3FF)
}

fn feishu_primary_btn_bg() -> AdaptiveColor {
    AdaptiveColor::rgb(0x1456F0, 0x2563EB)
}

fn semantic_accent_color(tone: Option<&str>) -> AdaptiveColor {
    match normalize_tone(tone) {
        "blue" | "wathet" => AdaptiveColor::rgb(0x1456F0, 0x60A5FA),
        "turquoise" | "green" => AdaptiveColor::rgb(0x15803D, 0x4ADE80),
        "yellow" | "orange" => AdaptiveColor::rgb(0xD97706, 0xF59E0B),
        "red" => AdaptiveColor::rgb(0xCC4B3C, 0xF87171),
        "purple" => AdaptiveColor::rgb(0x6D28D9, 0xA78BFA),
        _ => ui::muted_fg(),
    }
}

fn section_tint_bg(tone: Option<&str>) -> Option<AdaptiveColor> {
    let raw = tone.map(str::trim).filter(|s| !s.is_empty())?;
    let base = match raw.to_ascii_lowercase().as_str() {
        "blue" | "info" | "wathet" | "sky" | "cyan" => AdaptiveColor::rgb(0x1456F0, 0x60A5FA),
        "green" | "success" | "ok" | "turquoise" | "teal" => {
            AdaptiveColor::rgb(0x15803D, 0x4ADE80)
        }
        "orange" | "amber" | "yellow" | "warn" | "warning" => {
            AdaptiveColor::rgb(0xD97706, 0xF59E0B)
        }
        "red" | "danger" | "error" | "carmine" | "rose" => AdaptiveColor::rgb(0xCC4B3C, 0xF87171),
        "purple" | "violet" | "indigo" => AdaptiveColor::rgb(0x6D28D9, 0xA78BFA),
        "grey" | "gray" | "neutral" => AdaptiveColor::rgb(0x64748B, 0x94A3B8),
        _ => return None,
    };
    Some(base.opacity(0.09))
}

fn is_forbidden_mention_name(raw: &str) -> bool {
    let norm = raw.trim().trim_start_matches('@').trim().to_ascii_lowercase();
    matches!(
        norm.as_str(),
        "all" | "everyone" | "here" | "channel" | "所有人" | "全体成员" | "全体"
    )
}

fn update_card(store: AppStore, id: &OutboxId, mutate_fn: impl FnOnce(&mut FeishuCardSpec)) {
    let Some(mut card) = store.read_untracked(|app| app.outbox_draft_card(id)) else {
        return;
    };
    mutate_fn(&mut card);
    store.set_outbox_draft_card(id.clone(), card);
}

/// High-fidelity Feishu Card 2.0 WYSIWYG preview bound to the live editor buffer (`card` + `body` + `mentions`).
pub(crate) fn feishu_card_preview_view(
    store: AppStore,
    outbox_id: OutboxId,
    card_sig: Memo<Option<FeishuCardSpec>>,
    mentions_sig: Memo<Vec<String>>,
    body_text: impl Fn() -> String + Copy + 'static,
) -> impl IntoElement {
    let metrics = computed(move || {
        card_sig.with(|c| {
            c.as_ref()
                .map(|x| x.metrics.iter().cloned().enumerate().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let fields = computed(move || {
        card_sig.with(|c| {
            c.as_ref()
                .map(|x| x.fields.iter().cloned().enumerate().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let sections = computed(move || {
        card_sig.with(|c| {
            c.as_ref()
                .map(|x| x.sections.iter().cloned().enumerate().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let actions = computed(move || {
        card_sig.with(|c| {
            c.as_ref()
                .map(|x| x.actions.iter().cloned().enumerate().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let indexed_mentions = computed(move || {
        mentions_sig.with(|list| list.iter().cloned().enumerate().collect::<Vec<_>>())
    });
    let _ = outbox_id;

    when(
        move || card_sig.with(Option::is_some),
        move || {
            view()
                .test_id("feishu-card-preview")
                .gap_2()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            text("飞书卡片预览 · 所见即所发（Card 2.0）")
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::muted_fg),
                        ),
                )
                .child(
                    view()
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::surface_bg)
                        .overflow_hidden()
                        // 1. Colored Feishu header band (title + subtitle + tag pill)
                        .child(
                            view()
                                .test_id("feishu-card-preview-header")
                                .px_3p5()
                                .py_3()
                                .gap_1()
                                .bg(move || {
                                    card_sig.with(|c| {
                                        header_banner_bg(c.as_ref().and_then(|x| x.tone.as_deref()))
                                    })
                                })
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            text(move || {
                                                card_sig.with(|c| {
                                                    SharedString::from(
                                                        c.as_ref()
                                                            .map(|x| x.header.clone())
                                                            .unwrap_or_default(),
                                                    )
                                                })
                                            })
                                            .flex_1()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(header_ink),
                                        )
                                        .child(when(
                                            move || {
                                                card_sig.with(|c| {
                                                    c.as_ref()
                                                        .and_then(|x| x.tag.as_deref())
                                                        .is_some_and(|t| !t.trim().is_empty())
                                                })
                                            },
                                            move || {
                                                view()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded(px(999.0))
                                                    .bg(header_tag_bg)
                                                    .child(
                                                        text(move || {
                                                            card_sig.with(|c| {
                                                                SharedString::from(
                                                                    c.as_ref()
                                                                        .and_then(|x| x.tag.clone())
                                                                        .unwrap_or_default(),
                                                                )
                                                            })
                                                        })
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(header_ink),
                                                    )
                                            },
                                        )),
                                )
                                .child(when(
                                    move || {
                                        card_sig.with(|c| {
                                            c.as_ref()
                                                .and_then(|x| x.subtitle.as_deref())
                                                .is_some_and(|s| !s.trim().is_empty())
                                        })
                                    },
                                    move || {
                                        text(move || {
                                            card_sig.with(|c| {
                                                SharedString::from(
                                                    c.as_ref()
                                                        .and_then(|x| x.subtitle.clone())
                                                        .unwrap_or_default(),
                                                )
                                            })
                                        })
                                        .text_xs()
                                        .text_color(header_subtitle_ink)
                                    },
                                )),
                        )
                        // Card body container
                        .child(
                            view()
                                .p_3p5()
                                .gap_3()
                                // 2. Explicit controlled `@mention` strip
                                .child(when(
                                    move || indexed_mentions.with(|m| !m.is_empty()),
                                    move || {
                                        view()
                                            .test_id("feishu-card-preview-mentions")
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_1p5()
                                            .px_2p5()
                                            .py_1p5()
                                            .rounded(px(6.0))
                                            .bg(ui::card_bg)
                                            .child(
                                                text("将真实 @ 提醒")
                                                    .text_xs()
                                                    .text_color(ui::muted_fg),
                                            )
                                            .child(each(
                                                indexed_mentions,
                                                |(idx, name): &(usize, String)| {
                                                    format!("{idx}:{name}")
                                                },
                                                |m_sig, _| {
                                                    let is_bad = computed(move || {
                                                        m_sig.with(|(_, n)| {
                                                            is_forbidden_mention_name(n)
                                                        })
                                                    });
                                                    view()
                                                        .px_2()
                                                        .py_0p5()
                                                        .rounded(px(999.0))
                                                        .bg(move || {
                                                            if is_bad.get() {
                                                                ui::status_danger_soft()
                                                            } else {
                                                                feishu_mention_bg()
                                                            }
                                                        })
                                                        .child(
                                                            text(move || {
                                                                m_sig.with(|(_, name)| {
                                                                    let clean = name
                                                                        .trim()
                                                                        .trim_start_matches('@');
                                                                    SharedString::from(format!(
                                                                        "@{clean}"
                                                                    ))
                                                                })
                                                            })
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(move || {
                                                                if is_bad.get() {
                                                                    ui::status_danger_color()
                                                                } else {
                                                                    feishu_mention_fg()
                                                                }
                                                            }),
                                                        )
                                                },
                                            ))
                                    },
                                ))
                                // 3. Multi-column metrics strip
                                .child(when(
                                    move || metrics.with(|m| !m.is_empty()),
                                    move || {
                                        view()
                                            .test_id("feishu-card-preview-metrics")
                                            .flex_row()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(each(
                                                metrics,
                                                |(idx, _): &(usize, FeishuCardMetric)| *idx,
                                                |m_sig, _| {
                                                    view()
                                                        .flex_1()
                                                        .min_w(px(120.0))
                                                        .p_2p5()
                                                        .gap_0p5()
                                                        .rounded(px(6.0))
                                                        .bg(ui::card_bg)
                                                        .child(
                                                            text(move || {
                                                                m_sig.with(|(_, m)| {
                                                                    SharedString::from(
                                                                        m.label.clone(),
                                                                    )
                                                                })
                                                            })
                                                            .text_xs()
                                                            .text_color(ui::muted_fg),
                                                        )
                                                        .child(
                                                            text(move || {
                                                                m_sig.with(|(_, m)| {
                                                                    SharedString::from(
                                                                        m.value.clone(),
                                                                    )
                                                                })
                                                            })
                                                            .text_base()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(move || {
                                                                m_sig.with(|(_, m)| {
                                                                    if m.tone
                                                                        .as_deref()
                                                                        .is_some_and(|t| {
                                                                            !t.trim().is_empty()
                                                                        })
                                                                    {
                                                                        semantic_accent_color(
                                                                            m.tone.as_deref(),
                                                                        )
                                                                    } else {
                                                                        ui::fg()
                                                                    }
                                                                })
                                                            }),
                                                        )
                                                        .child(when(
                                                            move || {
                                                                m_sig.with(|(_, m)| {
                                                                    m.hint
                                                                        .as_deref()
                                                                        .is_some_and(|h| {
                                                                            !h.trim().is_empty()
                                                                        })
                                                                })
                                                            },
                                                            move || {
                                                                text(move || {
                                                                    m_sig.with(|(_, m)| {
                                                                        SharedString::from(
                                                                            m.hint
                                                                                .clone()
                                                                                .unwrap_or_default(
                                                                                ),
                                                                        )
                                                                    })
                                                                })
                                                                .text_xs()
                                                                .text_color(ui::muted_fg)
                                                            },
                                                        ))
                                                },
                                            ))
                                    },
                                ))
                                // 4. Two-column key-value fields WITH Markdown rendering
                                .child(when(
                                    move || fields.with(|f| !f.is_empty()),
                                    move || {
                                        view()
                                            .test_id("feishu-card-preview-fields")
                                            .flex_row()
                                            .flex_wrap()
                                            .gap_3()
                                            .child(each(
                                                fields,
                                                |(idx, _): &(usize, FeishuCardField)| *idx,
                                                |f_sig, _| {
                                                    let val_text = move || {
                                                        f_sig.with(|(_, f)| f.value.clone())
                                                    };
                                                    view()
                                                        .min_w(px(160.0))
                                                        .flex_1()
                                                        .gap_0p5()
                                                        .child(
                                                            text(move || {
                                                                f_sig.with(|(_, f)| {
                                                                    SharedString::from(
                                                                        f.label.clone(),
                                                                    )
                                                                })
                                                            })
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(ui::muted_fg),
                                                        )
                                                        .child(streaming_markdown_view(
                                                            val_text,
                                                            || false,
                                                        ))
                                                },
                                            ))
                                    },
                                ))
                                // 5. Primary Markdown body (1:1 with `feishu_card_payload` body)
                                .child(when(
                                    move || !body_text().trim().is_empty(),
                                    move || {
                                        view()
                                            .test_id("feishu-card-preview-body")
                                            .child(streaming_markdown_view(body_text, || false))
                                    },
                                ))
                                // 6. Grouped Markdown sections (with optional tinted callout surfaces)
                                .child(when(
                                    move || sections.with(|s| !s.is_empty()),
                                    move || {
                                        view()
                                            .test_id("feishu-card-preview-sections")
                                            .gap_2()
                                            .child(each(
                                                sections,
                                                |(idx, _): &(usize, FeishuCardSection)| *idx,
                                                |s_sig, _| {
                                                    let md_text = move || {
                                                        s_sig.with(|(_, s)| s.markdown.clone())
                                                    };
                                                    let has_tint = computed(move || {
                                                        s_sig.with(|(_, s)| {
                                                            section_tint_bg(s.tone.as_deref())
                                                                .is_some()
                                                        })
                                                    });
                                                    view()
                                                        .p_2p5()
                                                        .gap_1()
                                                        .rounded(px(6.0))
                                                        .bg(move || {
                                                            s_sig.with(|(_, s)| {
                                                                section_tint_bg(s.tone.as_deref())
                                                                    .unwrap_or_else(ui::surface_bg)
                                                            })
                                                        })
                                                        .border_1()
                                                        .border_color(move || {
                                                            if has_tint.get() {
                                                                s_sig.with(|(_, s)| {
                                                                    semantic_accent_color(
                                                                        s.tone.as_deref(),
                                                                    )
                                                                    .opacity(0.28)
                                                                })
                                                            } else {
                                                                ui::border_color()
                                                            }
                                                        })
                                                        .child(when(
                                                            move || {
                                                                s_sig.with(|(_, s)| {
                                                                    s.title
                                                                        .as_deref()
                                                                        .is_some_and(|t| {
                                                                            !t.trim().is_empty()
                                                                        })
                                                                })
                                                            },
                                                            move || {
                                                                text(move || {
                                                                    s_sig.with(|(_, s)| {
                                                                        SharedString::from(
                                                                            s.title
                                                                                .clone()
                                                                                .unwrap_or_default(
                                                                                ),
                                                                        )
                                                                    })
                                                                })
                                                                .text_xs()
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(ui::fg)
                                                            },
                                                        ))
                                                        .child(streaming_markdown_view(
                                                            md_text,
                                                            || false,
                                                        ))
                                                },
                                            ))
                                    },
                                ))
                                // 7. Action buttons (Feishu primary solid blue / secondary bordered + open_url)
                                .child(when(
                                    move || actions.with(|a| !a.is_empty()),
                                    move || {
                                        view()
                                            .test_id("feishu-card-preview-actions")
                                            .pt_2p5()
                                            .border_t_1()
                                            .border_color(ui::border_color)
                                            .flex_row()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(each(
                                                actions,
                                                |(idx, _): &(usize, FeishuCardAction)| *idx,
                                                move |a_sig, _| {
                                                    let is_primary = computed(move || {
                                                        a_sig.with(|(_, a)| a.primary)
                                                    });
                                                    let has_url = computed(move || {
                                                        a_sig.with(|(_, a)| {
                                                            a.url
                                                                .as_deref()
                                                                .is_some_and(|u| {
                                                                    !u.trim().is_empty()
                                                                })
                                                        })
                                                    });
                                                    view()
                                                        .px_3()
                                                        .py_1p5()
                                                        .rounded(px(6.0))
                                                        .border_1()
                                                        .border_color(move || {
                                                            if is_primary.get() {
                                                                feishu_primary_btn_bg()
                                                            } else {
                                                                ui::border_color()
                                                            }
                                                        })
                                                        .bg(move || {
                                                            if is_primary.get() {
                                                                feishu_primary_btn_bg()
                                                            } else {
                                                                ui::surface_bg()
                                                            }
                                                        })
                                                        .on_press(move || {
                                                            let url = a_sig.with_untracked(
                                                                |(_, a)| a.url.clone(),
                                                            );
                                                            if let Some(u) = url
                                                                && !u.trim().is_empty()
                                                            {
                                                                store.open_markdown_link(u, None);
                                                            }
                                                        })
                                                        .child(
                                                            text(move || {
                                                                a_sig.with(|(_, a)| {
                                                                    let suffix = if has_url.get() {
                                                                        " ↗"
                                                                    } else {
                                                                        ""
                                                                    };
                                                                    SharedString::from(format!(
                                                                        "{}{suffix}",
                                                                        a.label
                                                                    ))
                                                                })
                                                            })
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(move || {
                                                                if is_primary.get() {
                                                                    header_ink()
                                                                } else {
                                                                    ui::fg()
                                                                }
                                                            }),
                                                        )
                                                },
                                            ))
                                    },
                                ))
                                // 8. Muted footer notation
                                .child(when(
                                    move || {
                                        card_sig.with(|c| {
                                            c.as_ref()
                                                .and_then(|x| x.note.as_deref())
                                                .is_some_and(|n| !n.trim().is_empty())
                                        })
                                    },
                                    move || {
                                        view()
                                            .pt_2()
                                            .border_t_1()
                                            .border_color(ui::border_color)
                                            .child(
                                                text(move || {
                                                    card_sig.with(|c| {
                                                        SharedString::from(
                                                            c.as_ref()
                                                                .and_then(|x| x.note.clone())
                                                                .unwrap_or_default(),
                                                        )
                                                    })
                                                })
                                                .text_xs()
                                                .text_color(ui::muted_fg),
                                            )
                                    },
                                )),
                        ),
                )
        },
    )
}

/// Controlled `@mention` pills + add/remove editor shared by both Feishu card and plain Feishu drafts.
pub(crate) fn feishu_mentions_editor_bar(
    store: AppStore,
    outbox_id: OutboxId,
    mentions_sig: Memo<Vec<String>>,
    is_editable: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let draft_input = signal(String::new());
    let indexed = computed(move || {
        mentions_sig.with(|list| list.iter().cloned().enumerate().collect::<Vec<_>>())
    });
    let has_forbidden = computed(move || {
        mentions_sig.with(|list| list.iter().any(|m| is_forbidden_mention_name(m)))
    });

    let add_mention = {
        let id = outbox_id.clone();
        move |raw: String| {
            let mut next = store.read_untracked(|app| app.outbox_draft_mentions(&id));
            let mut added = false;
            for piece in raw.split([',', '，', '、', '\n', ' ']) {
                let name = piece.trim().trim_start_matches('@').trim();
                if name.is_empty() {
                    continue;
                }
                if !next.iter().any(|existing| existing == name) {
                    next.push(name.to_owned());
                    added = true;
                }
            }
            if added {
                store.set_outbox_draft_mentions(id.clone(), next);
            }
            draft_input.set(String::new());
        }
    };

    view()
        .test_id("outbox-mentions-editor")
        .p_3()
        .gap_2()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(section_label("受控真 @人 提醒（由主侧安全映射为飞书 <at>）"))
                .child(when(
                    move || has_forbidden.get(),
                    || {
                        text("禁止 @all / @所有人，保存将被硬拦截")
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::status_danger_color)
                    },
                )),
        )
        .child(when(
            move || indexed.with(|m| !m.is_empty()),
            move || {
                let id_rm = outbox_id.clone();
                view().flex_row().flex_wrap().gap_1p5().child(each(
                    indexed,
                    |(idx, name): &(usize, String)| format!("{idx}:{name}"),
                    move |m_sig, _| {
                        let id_rm = id_rm.clone();
                        let bad = computed(move || {
                            m_sig.with(|(_, n)| is_forbidden_mention_name(n))
                        });
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_0p5()
                            .rounded(px(999.0))
                            .bg(move || {
                                if bad.get() {
                                    ui::status_danger_soft()
                                } else {
                                    feishu_mention_bg()
                                }
                            })
                            .child(
                                text(move || {
                                    m_sig.with(|(_, n)| SharedString::from(format!("@{n}")))
                                })
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || {
                                    if bad.get() {
                                        ui::status_danger_color()
                                    } else {
                                        feishu_mention_fg()
                                    }
                                }),
                            )
                            .child(when(is_editable, move || {
                                let id_del = id_rm.clone();
                                view()
                                    .px_1()
                                    .on_press(move || {
                                        let target = m_sig.get_untracked().1;
                                        let mut list = store.read_untracked(|app| {
                                            app.outbox_draft_mentions(&id_del)
                                        });
                                        list.retain(|x| x != &target);
                                        store.set_outbox_draft_mentions(id_del.clone(), list);
                                    })
                                    .child(text("×").text_xs().text_color(feishu_mention_fg))
                            }))
                    },
                ))
            },
        ))
        .child(when(is_editable, {
            let add_enter = add_mention.clone();
            let add_btn = add_mention;
            move || {
                let add_enter = add_enter.clone();
                let add_btn = add_btn.clone();
                view()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(ime_input_field(
                        "outbox-mention-input",
                        "输入同事飞书姓名后回车添加（支持逗号分隔，严禁 @all）…",
                        || false,
                        move || draft_input.get(),
                        move |v| draft_input.set(v.to_owned()),
                        move |v| add_enter(v.to_owned()),
                    ))
                    .child(action_button(
                        "outbox-mention-add-btn",
                        "添加 @人",
                        false,
                        move || draft_input.with(|s| s.trim().is_empty()),
                        move || add_btn(draft_input.get_untracked()),
                    ))
            }
        }))
}

/// In-place WYSIWYG structured editor for Feishu Card 2.0 header/tone/metrics/fields/sections/actions/note.
pub(crate) fn feishu_card_editor_panel(
    store: AppStore,
    outbox_id: OutboxId,
    card_sig: Memo<Option<FeishuCardSpec>>,
    is_editable: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let expanded = signal(true);
    let metrics = computed(move || {
        card_sig.with(|c| {
            c.as_ref()
                .map(|x| x.metrics.iter().cloned().enumerate().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let fields = computed(move || {
        card_sig.with(|c| {
            c.as_ref()
                .map(|x| x.fields.iter().cloned().enumerate().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let sections = computed(move || {
        card_sig.with(|c| {
            c.as_ref()
                .map(|x| x.sections.iter().cloned().enumerate().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let actions = computed(move || {
        card_sig.with(|c| {
            c.as_ref()
                .map(|x| x.actions.iter().cloned().enumerate().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });

    when(is_editable, move || {
        let id_convert = outbox_id.clone();
        let id_ed = outbox_id.clone();
        view()
            .gap_2()
            // Offer 1-click upgrade from plain Feishu text to structured Card 2.0.
            .child(when(
                move || card_sig.with(Option::is_none),
                move || {
                    let id_c = id_convert.clone();
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .p_2p5()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::card_bg)
                        .child(
                            text("当前为飞书纯文本消息，可升级为 Card 2.0 结构化卡片")
                                .text_xs()
                                .text_color(ui::muted_fg),
                        )
                        .child(action_button(
                            "outbox-convert-to-card-btn",
                            "转为飞书卡片",
                            false,
                            || false,
                            move || {
                                let default_title = store
                                    .read_untracked(|app| app.outbox_draft_text(&id_c))
                                    .lines()
                                    .next()
                                    .unwrap_or("进度同步")
                                    .chars()
                                    .take(28)
                                    .collect::<String>();
                                store.set_outbox_draft_card(
                                    id_c.clone(),
                                    FeishuCardSpec {
                                        header: if default_title.trim().is_empty() {
                                            "进度同步".to_owned()
                                        } else {
                                            default_title
                                        },
                                        tone: Some("blue".to_owned()),
                                        ..Default::default()
                                    },
                                );
                            },
                        ))
                },
            ))
            // Structured Card 2.0 in-place editor
            .child(when(
                move || card_sig.with(Option::is_some),
                move || {
                    let id_h = id_ed.clone();
                    let id_sub = id_ed.clone();
                    let id_tag = id_ed.clone();
                    let id_tone = id_ed.clone();
                    let id_note = id_ed.clone();
                    let id_m = id_ed.clone();
                    let id_m_add = id_ed.clone();
                    let id_f = id_ed.clone();
                    let id_f_add = id_ed.clone();
                    let id_s = id_ed.clone();
                    let id_s_add = id_ed.clone();
                    let id_a = id_ed.clone();
                    let id_a_add = id_ed.clone();

                    view()
                        .test_id("feishu-card-editor")
                        .p_3()
                        .gap_3()
                        .rounded(ui::radius)
                        .border_1()
                        .border_color(ui::border_color)
                        .bg(ui::card_bg)
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(section_label("卡片结构编辑 · 修改实时刷新上方预览与校验码"))
                                .child(quiet_button(
                                    "feishu-card-editor-toggle",
                                    move || {
                                        if expanded.get() {
                                            "收起"
                                        } else {
                                            "展开编辑"
                                        }
                                    },
                                    || false,
                                    || false,
                                    move || expanded.set(!expanded.get_untracked()),
                                )),
                        )
                        .child(when(move || expanded.get(), move || {
                            let id_h = id_h.clone();
                            let id_sub = id_sub.clone();
                            let id_tag = id_tag.clone();
                            let id_tone = id_tone.clone();
                            let id_note = id_note.clone();
                            let id_m = id_m.clone();
                            let id_m_add = id_m_add.clone();
                            let id_f = id_f.clone();
                            let id_f_add = id_f_add.clone();
                            let id_s = id_s.clone();
                            let id_s_add = id_s_add.clone();
                            let id_a = id_a.clone();
                            let id_a_add = id_a_add.clone();

                            view()
                                .gap_3()
                                // Theme tone selector chips
                                .child(
                                    view()
                                        .gap_1()
                                        .child(text("顶部色条色系").text_xs().text_color(ui::muted_fg))
                                        .child(
                                            view()
                                                .flex_row()
                                                .flex_wrap()
                                                .gap_1p5()
                                                .children(TONE_PRESETS.iter().map(|&(key, label)| {
                                                    let id_t = id_tone.clone();
                                                    let active = computed(move || {
                                                        card_sig.with(|c| {
                                                            normalize_tone(
                                                                c.as_ref()
                                                                    .and_then(|x| x.tone.as_deref()),
                                                            ) == key
                                                        })
                                                    });
                                                    let tone_tid = format!("card-tone-{key}");
                                                    view()
                                                        .test_id(&tone_tid)
                                                        .flex_row()
                                                        .items_center()
                                                        .gap_1()
                                                        .px_2()
                                                        .py_1()
                                                        .rounded(px(999.0))
                                                        .border_1()
                                                        .border_color(move || {
                                                            if active.get() {
                                                                header_banner_bg(Some(key))
                                                            } else {
                                                                ui::border_color()
                                                            }
                                                        })
                                                        .bg(move || {
                                                            if active.get() {
                                                                header_banner_bg(Some(key))
                                                                    .opacity(0.14)
                                                            } else {
                                                                ui::surface_bg()
                                                            }
                                                        })
                                                        .on_press(move || {
                                                            update_card(store, &id_t, |c| {
                                                                c.tone = Some(key.to_owned());
                                                            });
                                                        })
                                                        .child(
                                                            view()
                                                                .size(px(8.0))
                                                                .rounded(px(999.0))
                                                                .bg(move || {
                                                                    header_banner_bg(Some(key))
                                                                }),
                                                        )
                                                        .child(
                                                            text(label)
                                                                .text_xs()
                                                                .text_color(ui::fg),
                                                        )
                                                })),
                                        ),
                                )
                                // Header / Subtitle / Tag
                                .child(
                                    view()
                                        .gap_1p5()
                                        .child(text("卡片标题").text_xs().text_color(ui::muted_fg))
                                        .child(text_field(
                                            "card-edit-header",
                                            "卡片标题（必填）…",
                                            false,
                                            move || {
                                                card_sig.with(|c| {
                                                    c.as_ref()
                                                        .map(|x| x.header.clone())
                                                        .unwrap_or_default()
                                                })
                                            },
                                            move |v| {
                                                update_card(store, &id_h, |c| {
                                                    c.header = v.to_owned();
                                                });
                                            },
                                        ))
                                        .child(
                                            view()
                                                .flex_row()
                                                .gap_2()
                                                .child(
                                                    view().flex_1().gap_1().child(
                                                        text("副标题")
                                                            .text_xs()
                                                            .text_color(ui::muted_fg),
                                                    ).child(text_field(
                                                        "card-edit-subtitle",
                                                        "可选副标题…",
                                                        false,
                                                        move || {
                                                            card_sig.with(|c| {
                                                                c.as_ref()
                                                                    .and_then(|x| {
                                                                        x.subtitle.clone()
                                                                    })
                                                                    .unwrap_or_default()
                                                            })
                                                        },
                                                        move |v| {
                                                            update_card(store, &id_sub, |c| {
                                                                c.subtitle = (!v.trim().is_empty())
                                                                    .then(|| v.to_owned());
                                                            });
                                                        },
                                                    )),
                                                )
                                                .child(
                                                    view().w(px(140.0)).gap_1().child(
                                                        text("顶部标签")
                                                            .text_xs()
                                                            .text_color(ui::muted_fg),
                                                    ).child(text_field(
                                                        "card-edit-tag",
                                                        "如：待确认",
                                                        false,
                                                        move || {
                                                            card_sig.with(|c| {
                                                                c.as_ref()
                                                                    .and_then(|x| x.tag.clone())
                                                                    .unwrap_or_default()
                                                            })
                                                        },
                                                        move |v| {
                                                            update_card(store, &id_tag, |c| {
                                                                c.tag = (!v.trim().is_empty())
                                                                    .then(|| v.to_owned());
                                                            });
                                                        },
                                                    )),
                                                ),
                                        ),
                                )
                                // Metrics list editor
                                .child(
                                    view()
                                        .gap_1p5()
                                        .child(
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    text("指标卡（metrics）")
                                                        .text_xs()
                                                        .text_color(ui::muted_fg),
                                                )
                                                .child(chip_button(
                                                    "card-add-metric-btn",
                                                    "+ 添加指标",
                                                    || false,
                                                    move || {
                                                        update_card(store, &id_m_add, |c| {
                                                            c.metrics.push(FeishuCardMetric {
                                                                label: "指标名".to_owned(),
                                                                value: "0".to_owned(),
                                                                hint: None,
                                                                tone: Some("blue".to_owned()),
                                                            });
                                                        });
                                                    },
                                                )),
                                        )
                                        .child(each(
                                            metrics,
                                            |(idx, _): &(usize, FeishuCardMetric)| *idx,
                                            move |m_sig, _| {
                                                let idx = m_sig.get_untracked().0;
                                                let id_l = id_m.clone();
                                                let id_v = id_m.clone();
                                                let id_h = id_m.clone();
                                                let id_del = id_m.clone();
                                                view()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(view().w(px(100.0)).child(text_field(
                                                        &format!("card-metric-label-{idx}"),
                                                        "指标名",
                                                        false,
                                                        move || {
                                                            m_sig.with(|(_, m)| m.label.clone())
                                                        },
                                                        move |v| {
                                                            update_card(store, &id_l, |c| {
                                                                if let Some(m) =
                                                                    c.metrics.get_mut(idx)
                                                                {
                                                                    m.label = v.to_owned();
                                                                }
                                                            });
                                                        },
                                                    )))
                                                    .child(view().w(px(90.0)).child(text_field(
                                                        &format!("card-metric-value-{idx}"),
                                                        "数值",
                                                        false,
                                                        move || {
                                                            m_sig.with(|(_, m)| m.value.clone())
                                                        },
                                                        move |v| {
                                                            update_card(store, &id_v, |c| {
                                                                if let Some(m) =
                                                                    c.metrics.get_mut(idx)
                                                                {
                                                                    m.value = v.to_owned();
                                                                }
                                                            });
                                                        },
                                                    )))
                                                    .child(view().flex_1().child(text_field(
                                                        &format!("card-metric-hint-{idx}"),
                                                        "补充说明（可选）",
                                                        false,
                                                        move || {
                                                            m_sig.with(|(_, m)| {
                                                                m.hint.clone().unwrap_or_default()
                                                            })
                                                        },
                                                        move |v| {
                                                            update_card(store, &id_h, |c| {
                                                                if let Some(m) =
                                                                    c.metrics.get_mut(idx)
                                                                {
                                                                    m.hint = (!v.trim().is_empty())
                                                                        .then(|| v.to_owned());
                                                                }
                                                            });
                                                        },
                                                    )))
                                                    .child(quiet_button(
                                                        &format!("card-metric-del-{idx}"),
                                                        "删",
                                                        || false,
                                                        || false,
                                                        move || {
                                                            update_card(store, &id_del, |c| {
                                                                if idx < c.metrics.len() {
                                                                    c.metrics.remove(idx);
                                                                }
                                                            });
                                                        },
                                                    ))
                                            },
                                        )),
                                )
                                // Key-value fields editor
                                .child(
                                    view()
                                        .gap_1p5()
                                        .child(
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    text("键值字段（fields，支持 Markdown）")
                                                        .text_xs()
                                                        .text_color(ui::muted_fg),
                                                )
                                                .child(chip_button(
                                                    "card-add-field-btn",
                                                    "+ 添加字段",
                                                    || false,
                                                    move || {
                                                        update_card(store, &id_f_add, |c| {
                                                            c.fields.push(FeishuCardField {
                                                                label: "字段名".to_owned(),
                                                                value: "内容".to_owned(),
                                                            });
                                                        });
                                                    },
                                                )),
                                        )
                                        .child(each(
                                            fields,
                                            |(idx, _): &(usize, FeishuCardField)| *idx,
                                            move |f_sig, _| {
                                                let idx = f_sig.get_untracked().0;
                                                let id_l = id_f.clone();
                                                let id_v = id_f.clone();
                                                let id_del = id_f.clone();
                                                view()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(view().w(px(110.0)).child(text_field(
                                                        &format!("card-field-label-{idx}"),
                                                        "字段名",
                                                        false,
                                                        move || {
                                                            f_sig.with(|(_, f)| f.label.clone())
                                                        },
                                                        move |v| {
                                                            update_card(store, &id_l, |c| {
                                                                if let Some(f) =
                                                                    c.fields.get_mut(idx)
                                                                {
                                                                    f.label = v.to_owned();
                                                                }
                                                            });
                                                        },
                                                    )))
                                                    .child(view().flex_1().child(text_field(
                                                        &format!("card-field-value-{idx}"),
                                                        "字段内容（支持 **加粗** / 链接）",
                                                        false,
                                                        move || {
                                                            f_sig.with(|(_, f)| f.value.clone())
                                                        },
                                                        move |v| {
                                                            update_card(store, &id_v, |c| {
                                                                if let Some(f) =
                                                                    c.fields.get_mut(idx)
                                                                {
                                                                    f.value = v.to_owned();
                                                                }
                                                            });
                                                        },
                                                    )))
                                                    .child(quiet_button(
                                                        &format!("card-field-del-{idx}"),
                                                        "删",
                                                        || false,
                                                        || false,
                                                        move || {
                                                            update_card(store, &id_del, |c| {
                                                                if idx < c.fields.len() {
                                                                    c.fields.remove(idx);
                                                                }
                                                            });
                                                        },
                                                    ))
                                            },
                                        )),
                                )
                                // Grouped Markdown sections editor
                                .child(
                                    view()
                                        .gap_1p5()
                                        .child(
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    text("分组 Markdown 块（sections）")
                                                        .text_xs()
                                                        .text_color(ui::muted_fg),
                                                )
                                                .child(chip_button(
                                                    "card-add-section-btn",
                                                    "+ 添加分组块",
                                                    || false,
                                                    move || {
                                                        update_card(store, &id_s_add, |c| {
                                                            c.sections.push(FeishuCardSection {
                                                                title: Some("补充说明".to_owned()),
                                                                markdown: "- 要点一".to_owned(),
                                                                tone: Some("blue".to_owned()),
                                                            });
                                                        });
                                                    },
                                                )),
                                        )
                                        .child(each(
                                            sections,
                                            |(idx, _): &(usize, FeishuCardSection)| *idx,
                                            move |s_sig, _| {
                                                let idx = s_sig.get_untracked().0;
                                                let id_t = id_s.clone();
                                                let id_md = id_s.clone();
                                                let id_del = id_s.clone();
                                                view()
                                                    .p_2()
                                                    .gap_1p5()
                                                    .rounded(px(6.0))
                                                    .border_1()
                                                    .border_color(ui::border_color)
                                                    .bg(ui::surface_bg)
                                                    .child(
                                                        view()
                                                            .flex_row()
                                                            .items_center()
                                                            .gap_1p5()
                                                            .child(view().flex_1().child(
                                                                text_field(
                                                                    &format!(
                                                                        "card-section-title-{idx}"
                                                                    ),
                                                                    "分组小标题（可选）",
                                                                    false,
                                                                    move || {
                                                                        s_sig.with(|(_, s)| {
                                                                            s.title
                                                                                .clone()
                                                                                .unwrap_or_default()
                                                                        })
                                                                    },
                                                                    move |v| {
                                                                        update_card(
                                                                            store,
                                                                            &id_t,
                                                                            |c| {
                                                                                if let Some(s) = c
                                                                                    .sections
                                                                                    .get_mut(idx)
                                                                                {
                                                                                    s.title = (!v
                                                                                        .trim()
                                                                                        .is_empty())
                                                                                        .then(|| {
                                                                                            v.to_owned()
                                                                                        });
                                                                                }
                                                                            },
                                                                        );
                                                                    },
                                                                ),
                                                            ))
                                                            .child(quiet_button(
                                                                &format!("card-section-del-{idx}"),
                                                                "删",
                                                                || false,
                                                                || false,
                                                                move || {
                                                                    update_card(
                                                                        store,
                                                                        &id_del,
                                                                        |c| {
                                                                            if idx
                                                                                < c.sections.len()
                                                                            {
                                                                                c.sections
                                                                                    .remove(idx);
                                                                            }
                                                                        },
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(text_field(
                                                        &format!("card-section-md-{idx}"),
                                                        "分组 Markdown 正文…",
                                                        true,
                                                        move || {
                                                            s_sig.with(|(_, s)| s.markdown.clone())
                                                        },
                                                        move |v| {
                                                            update_card(store, &id_md, |c| {
                                                                if let Some(s) =
                                                                    c.sections.get_mut(idx)
                                                                {
                                                                    s.markdown = v.to_owned();
                                                                }
                                                            });
                                                        },
                                                    ))
                                            },
                                        )),
                                )
                                // Action buttons editor
                                .child(
                                    view()
                                        .gap_1p5()
                                        .child(
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    text("跳转按钮（actions · open_url）")
                                                        .text_xs()
                                                        .text_color(ui::muted_fg),
                                                )
                                                .child(chip_button(
                                                    "card-add-action-btn",
                                                    "+ 添加按钮",
                                                    || false,
                                                    move || {
                                                        update_card(store, &id_a_add, |c| {
                                                            c.actions.push(FeishuCardAction {
                                                                label: "查看文档".to_owned(),
                                                                primary: c.actions.is_empty(),
                                                                url: Some("https://".to_owned()),
                                                            });
                                                        });
                                                    },
                                                )),
                                        )
                                        .child(each(
                                            actions,
                                            |(idx, _): &(usize, FeishuCardAction)| *idx,
                                            move |a_sig, _| {
                                                let idx = a_sig.get_untracked().0;
                                                let id_l = id_a.clone();
                                                let id_u = id_a.clone();
                                                let id_p = id_a.clone();
                                                let id_del = id_a.clone();
                                                view()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(view().w(px(110.0)).child(text_field(
                                                        &format!("card-action-label-{idx}"),
                                                        "按钮文案",
                                                        false,
                                                        move || {
                                                            a_sig.with(|(_, a)| a.label.clone())
                                                        },
                                                        move |v| {
                                                            update_card(store, &id_l, |c| {
                                                                if let Some(a) =
                                                                    c.actions.get_mut(idx)
                                                                {
                                                                    a.label = v.to_owned();
                                                                }
                                                            });
                                                        },
                                                    )))
                                                    .child(view().flex_1().child(text_field(
                                                        &format!("card-action-url-{idx}"),
                                                        "https:// 跳转链接",
                                                        false,
                                                        move || {
                                                            a_sig.with(|(_, a)| {
                                                                a.url.clone().unwrap_or_default()
                                                            })
                                                        },
                                                        move |v| {
                                                            update_card(store, &id_u, |c| {
                                                                if let Some(a) =
                                                                    c.actions.get_mut(idx)
                                                                {
                                                                    a.url = (!v.trim().is_empty())
                                                                        .then(|| v.to_owned());
                                                                }
                                                            });
                                                        },
                                                    )))
                                                    .child(quiet_button(
                                                        &format!("card-action-primary-{idx}"),
                                                        move || {
                                                            a_sig.with(|(_, a)| {
                                                                if a.primary {
                                                                    "主按钮"
                                                                } else {
                                                                    "次按钮"
                                                                }
                                                            })
                                                        },
                                                        move || a_sig.with(|(_, a)| a.primary),
                                                        || false,
                                                        move || {
                                                            update_card(store, &id_p, |c| {
                                                                if let Some(a) =
                                                                    c.actions.get_mut(idx)
                                                                {
                                                                    a.primary = !a.primary;
                                                                }
                                                            });
                                                        },
                                                    ))
                                                    .child(quiet_button(
                                                        &format!("card-action-del-{idx}"),
                                                        "删",
                                                        || false,
                                                        || false,
                                                        move || {
                                                            update_card(store, &id_del, |c| {
                                                                if idx < c.actions.len() {
                                                                    c.actions.remove(idx);
                                                                }
                                                            });
                                                        },
                                                    ))
                                            },
                                        )),
                                )
                                // Footer note editor
                                .child(
                                    view()
                                        .gap_1()
                                        .child(
                                            text("灰字尾注（note）")
                                                .text_xs()
                                                .text_color(ui::muted_fg),
                                        )
                                        .child(text_field(
                                            "card-edit-note",
                                            "可选底部灰字说明…",
                                            false,
                                            move || {
                                                card_sig.with(|c| {
                                                    c.as_ref()
                                                        .and_then(|x| x.note.clone())
                                                        .unwrap_or_default()
                                                })
                                            },
                                            move |v| {
                                                update_card(store, &id_note, |c| {
                                                    c.note = (!v.trim().is_empty())
                                                        .then(|| v.to_owned());
                                                });
                                            },
                                        )),
                                )
                        }))
                },
            ))
    })
}
