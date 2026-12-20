//! Owner-only charts, reflection pages and an in-memory birth profile editor.

use std::io::Write;
use std::path::Path;

use nsh_core::{ResizeMode, element::ImageSrc, prelude::*};
use ut_client::chart_render::{rasterize_svg_to_png, rasterize_svg_to_rgba};
use ut_protocol::api::views::{BaziChartView, OwnerChartView, SelfPageSummaryView};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        action_button, clickable_row, empty_state, section_label, segmented_control, text_field,
    },
    markdown::streaming_markdown_view,
};

// Keep only the latest rasterized buffer per tab, keyed by `(hub_id, svg_source)` so switching
// hubs can never reuse a prior hub's personal diagram buffer.
type DiagramCache = Stored<Option<(String, String, Option<ImageSrc>)>>;

fn diagram(hub_id: Memo<String>, markup: Memo<String>, cache: DiagramCache) -> impl IntoElement {
    let rendered = signal(cache.with(|last| last.clone()));
    let ticket = stored(0u64);
    effect(move || {
        let hid = hub_id.get();
        let source = markup.get();
        if source.trim().is_empty() {
            rendered.set(None);
            return;
        }
        if let Some(cached) = cache.with(|last| {
            last.as_ref()
                .filter(|(h, s, _)| h == &hid && s == &source)
                .cloned()
        }) {
            rendered.set(Some(cached));
            return;
        }
        let my_ticket = ticket.with(|g| {
            *g = g.wrapping_add(1);
            *g
        });
        let source_bg = source.clone();
        spawn(async move {
            let raw = blocking(move || rasterize_svg_to_rgba(&source_bg, 1120).ok())
                .await
                .ok()
                .flatten();
            let img = raw.map(|(w, h, rgba)| {
                ImageSrc::rgba(w, h, rgba).size(Size::new(px(w as f32 / 2.0), px(h as f32 / 2.0)))
            });
            let is_current = ticket.try_with(|g| *g == my_ticket).unwrap_or(false);
            if !is_current {
                return;
            }
            let entry = (hid, source, img);
            let _ = cache.try_with(|last| *last = Some(entry.clone()));
            rendered.try_set(Some(entry));
        });
    });
    view().items_center().child(dynamic(move || {
        let hid = hub_id.get();
        markup.with(|source| {
            if source.trim().is_empty() {
                return empty_state("暂无图像，可在下方查看明细。").into_element();
            }
            match rendered.get() {
                Some((h, s, Some(src))) if h == hid && s == *source => image(src)
                    .test_id("chart-diagram")
                    .max_w(relative(1.0))
                    .object_fit(ResizeMode::Contain)
                    .into_element(),
                Some((h, s, None)) if h == hid && s == *source => svg(ImageSrc::svg_markup(source))
                    .test_id("chart-diagram")
                    .w_full()
                    .h(px(340.0))
                    .object_fit(ResizeMode::Contain)
                    .into_element(),
                _ => empty_state("正在绘制命盘图像…").into_element(),
            }
        })
    }))
}

fn write_png(dir: &Path, stem: &str, markup: &str) -> Result<String, &'static str> {
    let Ok(bytes) = rasterize_svg_to_png(markup, 1520) else {
        return Err("无法生成图片，请刷新命盘后重试。");
    };
    for idx in 1u32..=99 {
        let file_name = if idx == 1 {
            format!("{stem}.png")
        } else {
            format!("{stem}-{idx}.png")
        };
        let path = dir.join(&file_name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&path) {
            Ok(mut file) => {
                if file.write_all(&bytes).is_err() {
                    drop(file);
                    let _ = std::fs::remove_file(path);
                    return Err("图片未保存，请检查磁盘空间。");
                }
                return Ok(file_name);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("无法保存，请选择可写入的文件夹。"),
        }
    }
    Err("该文件夹已有过多同名图片，请另选文件夹。")
}

fn export_button(kind: &'static str, markup: Memo<String>) -> impl IntoElement {
    let status = signal(String::new());
    let busy = signal(false);
    let stem = if kind == "bazi" {
        "untread-bazi"
    } else {
        "untread-palace"
    };
    view()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap_2()
        .child(
            text(move || SharedString::from(status.get()))
                .text_xs()
                .text_color(ui::muted_fg),
        )
        .child(action_button(
            &format!("chart-export-{kind}-png"),
            "导出 PNG",
            false,
            move || busy.get() || markup.with(|s| s.trim().is_empty()),
            move || {
                let source = markup.get();
                busy.set(true);
                status.set(String::new());
                spawn(async move {
                    let folder = run_on_main_thread(|| {
                        ut_client::platform::pick_directory("选择命盘图片的保存文件夹")
                    })
                    .await;
                    let message = match folder {
                        Ok(Some(dir)) => {
                            match blocking(move || write_png(&dir, stem, &source)).await {
                                Ok(Ok(saved_name)) => format!("图片已保存 · {saved_name}"),
                                Ok(Err(msg)) => msg.to_owned(),
                                Err(_) => "图片导出失败，请重试。".to_owned(),
                            }
                        }
                        Ok(None) => "已取消导出".to_owned(),
                        Err(_) => "无法打开文件夹选择窗口。".to_owned(),
                    };
                    status.try_set(message);
                    busy.try_set(false);
                });
            },
        ))
}

fn pillars(chart: &BaziChartView) -> AnyElement {
    view()
        .flex_row()
        .flex_wrap()
        .gap_3()
        .children(chart.pillars.iter().enumerate().map(|(i, p)| {
            view()
                .test_id(&format!("chart-pillar-{i}"))
                .flex_1()
                .min_w(px(138.0))
                .gap_2()
                .p_4()
                .rounded(ui::radius)
                .border_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(section_label(p.label.clone()))
                .child(
                    text(p.gan_zhi.clone())
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg),
                )
                .child(
                    text(format!("{} · {}", p.nayin, p.ten_god))
                        .text_sm()
                        .text_color(ui::fg),
                )
                .child(
                    text(format!("藏干  {}", p.hidden_stems.join(" · ")))
                        .text_xs()
                        .text_color(ui::muted_fg),
                )
        }))
        .into_element()
}

fn palaces(chart: &BaziChartView) -> AnyElement {
    view()
        .flex_row()
        .flex_wrap()
        .gap_2()
        .children(chart.palaces.iter().enumerate().map(|(i, p)| {
            let marked = p.is_life_palace || p.is_body_palace;
            view()
                .test_id(&format!("chart-palace-{i}"))
                .w(relative(0.24))
                .min_w(px(130.0))
                .flex_grow(1.0)
                .p_3()
                .gap_1()
                .rounded(ui::radius)
                .border_1()
                .border_color(ui::border_color)
                .when(marked, |v| v.bg(ui::card_bg))
                .child(
                    view()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .child(
                            text(p.name.clone())
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                        )
                        .child(text(p.gan_zhi.clone()).text_sm().text_color(ui::fg)),
                )
                .child(
                    text(match &p.note {
                        Some(note) => format!("{}位 · {note}", p.branch),
                        None => format!("{}位", p.branch),
                    })
                    .text_xs()
                    .text_color(ui::muted_fg),
                )
        }))
        .into_element()
}

type Chart = Memo<Option<OwnerChartView>>;

fn chart_tab(
    hub_id: Memo<String>,
    chart: Chart,
    kind: &'static str,
    cache: DiagramCache,
) -> impl IntoElement {
    let bazi = computed(move || chart.with(|c| c.as_ref().and_then(|c| c.bazi.clone())));
    let markup = computed(move || {
        bazi.with(|b| {
            b.as_ref()
                .map(|b| {
                    if kind == "bazi" {
                        b.svg_markup.clone()
                    } else {
                        b.palace_svg_markup.clone()
                    }
                })
                .unwrap_or_default()
        })
    });
    view()
        .gap_4()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap_2()
                .child(
                    text(move || {
                        bazi.with(|b| {
                            SharedString::from(
                                b.as_ref()
                                    .map(|b| {
                                        if kind == "bazi" {
                                            format!(
                                                "日主 {}{} · 节气 {}",
                                                b.day_master, b.day_master_element, b.solar_term
                                            )
                                        } else {
                                            format!(
                                                "命宫 {} · 身宫 {}",
                                                b.life_palace, b.body_palace
                                            )
                                        }
                                    })
                                    .unwrap_or_default(),
                            )
                        })
                    })
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ui::fg),
                )
                .child(export_button(kind, markup)),
        )
        .child(diagram(hub_id, markup, cache))
        .child(dynamic(move || {
            bazi.with(|b| match b {
                Some(b) if kind == "bazi" => pillars(b),
                Some(b) => palaces(b),
                None => empty_state("暂无排盘结果，请刷新后重试。").into_element(),
            })
        }))
}

fn self_pages(store: AppStore, chart: Chart) -> impl IntoElement {
    let pages = computed(move || {
        chart.with(|c| c.as_ref().map(|c| c.self_pages.clone()).unwrap_or_default())
    });
    let loading = computed(move || store.read(|a| a.owner_self_page_loading));
    let failed = computed(move || store.read(|a| a.owner_self_page_error.is_some()));
    let selected =
        computed(move || store.read(|a| a.owner_self_page.as_ref().map(|page| page.path.clone())));
    let current = computed(move || {
        pages.with(|list| {
            list.iter()
                .any(|p| selected.with(|s| s.as_ref() == Some(&p.path)))
        })
    });
    view()
        .flex_row()
        .flex_wrap()
        .gap_4()
        .child(
            view()
                .w(px(226.0))
                .gap_2()
                .child(section_label("个人档案"))
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .gap_1p5()
                        .child(action_button(
                            "chart-chat-practice-btn",
                            "聊当前功课",
                            false,
                            || false,
                            move || {
                                store.open_main_chat();
                                store.set_composer_draft(
                                    "帮我看看当前的功课（self/practice.md），聊聊这阶段该练什么。"
                                        .to_owned(),
                                );
                            },
                        ))
                        .child(action_button(
                            "chart-chat-voice-btn",
                            "调说话口吻",
                            false,
                            || false,
                            move || {
                                store.open_main_chat();
                                store.set_composer_draft(
                                    "帮我读一下现在的 VOICE.md，我想微调一下你和我说话的口吻。"
                                        .to_owned(),
                                );
                            },
                        )),
                )
                .child(each(
                    pages,
                    |p: &SelfPageSummaryView| p.path.clone(),
                    move |row, _| {
                        let id = row.with(|p| {
                            p.path.replace(
                                |c: char| !c.is_alphanumeric() && c != '-' && c != '_',
                                "-",
                            )
                        });
                        clickable_row(
                            &format!("self-page-{id}"),
                            move || {
                                row.with(|p| {
                                    current.get()
                                        && !loading.get()
                                        && !failed.get()
                                        && selected.with(|s| s.as_ref() == Some(&p.path))
                                })
                            },
                            move || {
                                if !loading.get() {
                                    store.open_self_page(row.with(|p| p.path.clone()));
                                }
                            },
                            view()
                                .gap_1()
                                .p_2()
                                .child(
                                    text(move || row.with(|p| SharedString::from(p.title.clone())))
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ui::fg),
                                )
                                .child(
                                    text(move || {
                                        row.with(|p| {
                                            SharedString::from(p.summary.clone().unwrap_or_else(
                                                || {
                                                    match p.category.as_str() {
                                                        "voice" => "口吻",
                                                        "practice" => "功课",
                                                        "review" => "复盘",
                                                        "outlook" => "前瞻",
                                                        "chart" => "命盘",
                                                        _ => "笔记",
                                                    }
                                                    .to_owned()
                                                },
                                            ))
                                        })
                                    })
                                    .number_of_lines(2)
                                    .text_xs()
                                    .text_color(ui::muted_fg),
                                ),
                        )
                    },
                )),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(260.0))
                .gap_3()
                .p_4()
                .border_1()
                .border_color(ui::border_color)
                .rounded(ui::radius)
                .child(when(
                    move || loading.get(),
                    || empty_state("正在打开个人档案…"),
                ))
                .child(when(
                    move || !loading.get() && failed.get(),
                    || {
                        text("未能打开这篇档案，请重新选择。")
                            .text_sm()
                            .text_color(ui::status_danger_color)
                    },
                ))
                .child(when(
                    move || !loading.get() && !failed.get() && !current.get(),
                    move || {
                        text(move || {
                            if pages.with(Vec::is_empty) {
                                "还没有复盘或前瞻。"
                            } else {
                                "请选择一篇档案阅读。"
                            }
                        })
                        .text_sm()
                        .text_color(ui::muted_fg)
                    },
                ))
                .child(when(
                    move || !loading.get() && !failed.get() && current.get(),
                    move || {
                        view()
                            .test_id("self-page-reader")
                            .gap_3()
                            .child(
                                text(move || {
                                    store.read(|a| {
                                        SharedString::from(
                                            a.owner_self_page
                                                .as_ref()
                                                .map(|p| p.title.clone())
                                                .unwrap_or_default(),
                                        )
                                    })
                                })
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::fg),
                            )
                            .child(streaming_markdown_view(
                                move || {
                                    store.read(|a| {
                                        a.owner_self_page
                                            .as_ref()
                                            .map(|p| p.content.clone())
                                            .unwrap_or_default()
                                    })
                                },
                                || false,
                            ))
                    },
                )),
        )
}

fn field(
    label: &'static str,
    id: &'static str,
    hint: &'static str,
    value: Signal<String>,
) -> impl IntoElement {
    view().gap_1().child(section_label(label)).child(text_field(
        id,
        hint,
        false,
        move || value.get(),
        move |v| value.set(v.to_owned()),
    ))
}

fn optional(value: Signal<String>) -> Option<String> {
    let s = value.get().trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn profile_form(
    store: AppStore,
    hub_id: Memo<String>,
    chart: Chart,
    tab: Signal<&'static str>,
) -> impl IntoElement {
    let date = signal(String::new());
    let time = signal(String::new());
    let timezone = signal(String::new());
    let place = signal(String::new());
    let gender = signal("");
    let hydrated_snapshot = stored(
        None::<(
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )>,
    );
    // Hydrate from server snapshot only when the hub or stored birth fields actually change,
    // so save rejections or transient disconnects never wipe the user's in-progress edits.
    effect(move || {
        let hid = hub_id.get();
        chart.with(|c| match c {
            Some(c) => {
                let key = (
                    hid,
                    c.birth_date.clone(),
                    c.birth_time.clone(),
                    c.timezone.clone(),
                    c.place.clone(),
                    c.gender.clone(),
                );
                let changed = hydrated_snapshot.with(|prev| {
                    if prev.as_ref() == Some(&key) {
                        false
                    } else {
                        *prev = Some(key);
                        true
                    }
                });
                if changed {
                    date.set(c.birth_date.clone().unwrap_or_default());
                    time.set(c.birth_time.clone().unwrap_or_default());
                    timezone.set(c.timezone.clone().unwrap_or_default());
                    place.set(c.place.clone().unwrap_or_default());
                    gender.set(match c.gender.as_deref() {
                        Some("female") => "female",
                        Some("male") => "male",
                        _ => "",
                    });
                }
            }
            None => {
                // Only clear fields when switching to a different hub (never on transient offline).
                let switched = hydrated_snapshot.with(|prev| {
                    if let Some((prev_hid, ..)) = prev
                        && *prev_hid != hid
                    {
                        *prev = None;
                        true
                    } else {
                        false
                    }
                });
                if switched {
                    date.set(String::new());
                    time.set(String::new());
                    timezone.set(String::new());
                    place.set(String::new());
                    gender.set("");
                }
            }
        })
    });
    let submitted = signal(false);
    let save_seq_before = signal(0u64);
    let saving = computed(move || store.read(|a| a.owner_chart_saving));
    effect(move || {
        if submitted.get() && !saving.get() {
            submitted.set(false);
            let before = save_seq_before.get_untracked();
            if store.read(|a| {
                a.owner_chart_save_seq != before
                    && a.owner_chart_error.is_none()
                    && a.session.connection.state().is_connected()
                    && a.owner_chart.as_ref().is_some_and(|c| c.configured)
            }) {
                tab.set("bazi");
            }
        }
    });
    let missing_datetime =
        move || date.with(|s| s.trim().is_empty()) || time.with(|s| s.trim().is_empty());
    let missing_gender = move || gender.with(|g| g.is_empty());
    let incomplete = move || missing_datetime() || missing_gender();
    view()
        .test_id("chart-profile-form")
        .max_w(px(580.0))
        .gap_3()
        .p_5()
        .rounded(ui::radius)
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::card_bg)
        .child(field(
            "出生日期",
            "chart-input-date",
            "例如 1990-05-18",
            date,
        ))
        .child(field("出生时间", "chart-input-time", "例如 08:30", time))
        .child(
            view()
                .flex_row()
                .gap_3()
                .items_center()
                .child(section_label("性别"))
                .child(segmented_control(
                    "chart-gender",
                    vec![("male", "男"), ("female", "女")],
                    move || gender.get(),
                    move |v| gender.set(v),
                )),
        )
        .child(field("时区", "chart-input-timezone", "UTC+8", timezone))
        .child(field(
            "出生地",
            "chart-input-place",
            "选填，例如 虚构城市",
            place,
        ))
        .child(when(incomplete, move || {
            text(move || {
                if missing_datetime() {
                    "请填写出生日期和出生时间。"
                } else {
                    "请选择性别。"
                }
            })
            .text_xs()
            .text_color(ui::status_pending_color)
        }))
        .child(view().flex_row().child(action_button(
            "chart-save-profile-btn",
            "保存并排盘",
            true,
            move || {
                incomplete()
                    || saving.get()
                    || store.read(|a| {
                        a.owner_chart_loading || !a.session.connection.state().is_connected()
                    })
            },
            move || {
                save_seq_before.set(store.read_untracked(|a| a.owner_chart_save_seq));
                let sent = store.save_owner_self_profile(
                    date.get().trim().to_owned(),
                    time.get().trim().to_owned(),
                    gender.get().to_owned(),
                    optional(timezone),
                    optional(place),
                );
                submitted.set(sent);
            },
        )))
        .child(
            text("出生信息仅保存在主端个人档案，离线时不会写入本机缓存。")
                .text_xs()
                .text_color(ui::muted_fg),
        )
}

pub(crate) fn chart_view(store: AppStore) -> AnyElement {
    let tab = signal(store.read_untracked(|a| a.chart_tab_target));
    let tab_intent = computed(move || store.read(|a| (a.chart_tab_seq, a.chart_tab_target)));
    let last_tab_seq = stored(store.read_untracked(|a| a.chart_tab_seq));
    effect(move || {
        let (seq, target) = tab_intent.get();
        let changed = last_tab_seq.with(|prev| {
            if *prev == seq {
                false
            } else {
                *prev = seq;
                true
            }
        });
        if changed {
            tab.set(target);
        }
    });
    let hub_id = computed(move || store.read(|a| a.session.store.hub_id.0.clone()));
    let chart = computed(move || {
        store.read(|a| {
            // `reset_per_hub_ui_state` clears `owner_chart` on hub switches/unpair; keeping the
            // valid snapshot across save errors preserves charts while showing the error banner.
            if a.session.connection.state().is_connected() && !a.owner_chart_loading {
                a.owner_chart.clone()
            } else {
                None
            }
        })
    });
    let busy = computed(move || store.read(|a| a.owner_chart_loading || a.owner_chart_saving));
    let connected = computed(move || store.read(|a| a.session.connection.state().is_connected()));
    let offline = computed(move || !connected.get());
    let unpaired = computed(move || store.read(|a| a.is_unpaired()));
    // Auto-refresh once a live connection settles if Chart was opened while offline.
    effect(move || {
        if connected.get()
            && store.read_untracked(|a| {
                a.owner_chart.is_none()
                    && !a.owner_chart_loading
                    && !a.owner_chart_saving
                    && a.owner_chart_error.is_none()
            })
        {
            store.refresh_owner_chart();
        }
    });
    let bazi_cache = stored(None);
    let palace_cache = stored(None);
    let header = view()
        .gap_3()
        .px_6()
        .py_4()
        .border_b_1()
        .border_color(ui::border_color)
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap_3()
                .child(
                    text("命盘与自我档案")
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg),
                )
                .child(
                    view()
                        .px_2()
                        .py_1()
                        .bg(ui::muted_bg)
                        .rounded(ui::radius)
                        .child(
                            text("仅本人可见 · 不入知识库")
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::fg),
                        ),
                )
                .child(view().flex_1())
                .child(action_button(
                    "chart-refresh-btn",
                    "刷新",
                    false,
                    move || busy.get() || offline.get(),
                    move || store.refresh_owner_chart(),
                )),
        )
        .child(when(
            move || chart.with(|c| c.as_ref().is_some_and(|v| v.configured)),
            move || {
                text(move || {
                    chart.with(|c| {
                        SharedString::from(
                            c.as_ref()
                                .map(|v| match &v.bazi {
                                    Some(b) => format!(
                                        "公历 {} · 农历 {} · 生肖 {}",
                                        b.solar_text, b.lunar_text, b.zodiac
                                    ),
                                    None => v.profile_summary.clone().unwrap_or_default(),
                                })
                                .unwrap_or_default(),
                        )
                    })
                })
                .test_id("chart-summary")
                .text_sm()
                .tabular_nums()
                .text_color(ui::muted_fg)
            },
        ))
        .child(view().flex_row().child(segmented_control(
            "chart-tab",
            vec![
                ("bazi", "四柱八字"),
                ("palace", "十二宫盘"),
                ("self", "复盘与前瞻"),
                ("profile", "档案设置"),
            ],
            move || tab.get(),
            move |v| tab.set(v),
        )));
    let body = view()
        .max_w(px(960.0))
        .self_center()
        .w_full()
        .gap_4()
        .p_6()
        .child(when(
            move || offline.get(),
            || empty_state("当前离线，连接后可刷新或保存档案。"),
        ))
        .child(when(
            move || busy.get(),
            move || {
                text(move || {
                    store.read(|a| {
                        if a.owner_chart_saving {
                            "正在保存并排盘…"
                        } else {
                            "正在更新个人档案…"
                        }
                    })
                })
                .text_sm()
                .text_color(ui::muted_fg)
            },
        ))
        .child(when(
            move || store.read(|a| a.owner_chart_error.is_some()),
            move || {
                text(move || {
                    store.read(|a| {
                        SharedString::from(
                            a.owner_chart_error
                                .clone()
                                .unwrap_or_default()
                                .replace("self.yaml", "个人档案"),
                        )
                    })
                })
                .test_id("chart-error")
                .text_sm()
                .text_color(ui::status_danger_color)
            },
        ))
        .child(when(
            move || chart.with(|c| c.as_ref().is_some_and(|c| c.notice.is_some())),
            move || {
                text(move || {
                    chart.with(|c| {
                        SharedString::from(
                            c.as_ref()
                                .and_then(|c| c.notice.clone())
                                .unwrap_or_default()
                                .replace("self.yaml", "个人档案"),
                        )
                    })
                })
                .text_sm()
                .text_color(ui::muted_fg)
            },
        ))
        .child(when(
            move || {
                chart.with(|c| c.as_ref().is_some_and(|c| !c.configured))
                    && matches!(tab.get(), "bazi" | "palace")
            },
            move || {
                view()
                    .p_5()
                    .gap_3()
                    .rounded(ui::radius)
                    .border_1()
                    .border_color(ui::border_color)
                    .bg(ui::card_bg)
                    .child(
                        text("填写出生日期与时间，即可查看四柱八字和十二宫盘。")
                            .text_sm()
                            .text_color(ui::fg),
                    )
                    .child(view().flex_row().child(action_button(
                        "chart-onboarding-profile-btn",
                        "填写出生档案",
                        true,
                        || false,
                        move || tab.set("profile"),
                    )))
            },
        ))
        .child(when(
            move || {
                !offline.get()
                    && !busy.get()
                    && store.read(|a| a.owner_chart_error.is_none())
                    && chart.with(Option::is_none)
                    && tab.get() != "profile"
            },
            || empty_state("暂时没有个人档案数据，可点击右上角「刷新」重新获取。"),
        ))
        .child(when(
            move || {
                chart.with(|c| c.as_ref().is_some_and(|c| c.configured))
                    && matches!(tab.get(), "bazi" | "palace")
            },
            move || {
                when(
                    move || tab.get() == "bazi",
                    move || chart_tab(hub_id, chart, "bazi", bazi_cache),
                )
                .otherwise(move || chart_tab(hub_id, chart, "palace", palace_cache))
            },
        ))
        .child(when(
            move || tab.get() == "self" && chart.with(Option::is_some),
            move || self_pages(store, chart),
        ))
        .child(when(
            move || tab.get() == "profile" && !unpaired.get(),
            move || profile_form(store, hub_id, chart, tab),
        ));
    view()
        .test_id("chart-view")
        .flex_1()
        .min_w(px(0.0))
        .bg(ui::surface_bg)
        .child(header)
        .child(scroll().flex_1().child(body))
        .into_element()
}
