//! Composer assists (T3 Code / legacy web ergonomics in Direction A v8 dress): the `/` popover
//! (session controls, the agent's commands, local skills), the `@` popover (workspace files, KB
//! hits), mention chips, the `ctx` meter with `/compact` and handoff, and the settings modal's
//! `技能与 MCP` tab.
//!
//! The popovers sit in the composer's flow right above the capsule (never absolute over an
//! `auto`-height parent), and each list scrolls inside an explicit height, so a list can never
//! collapse to 0pt.

use nsh_core::{keymap::When, prelude::*};
use ut_client::app_state::composer_assist::{
    ComposerMention, ContextTone, MentionCandidate, MentionSection, SlashCandidate, SlashSection,
    skill_badge,
};
use ut_client::app_state::{AssistTarget, DesktopAppState};
use ut_protocol::api::views::{McpServerSummary, SkillEntry};

use crate::store::AppStore;
use crate::ui::{
    self,
    controls::{
        action_button, clickable_row, empty_state, icon_button, pill_badge, quiet_button,
        quiet_button_with_tooltip, section_label, status_dot, text_field,
    },
    icons::{Icon, icon},
};

/// Popover row and section-header heights; the list height is computed from them.
const ROW_H: f32 = 34.0;
const HEADER_H: f32 = 24.0;
/// Longest a popover list gets before it scrolls.
pub(crate) const POPOVER_MAX_H: f32 = 280.0;

/// `a-b_c` stays, everything else becomes `-` (stable test ids from skill and server names).
pub(crate) fn sanitize_id(raw: &str) -> String {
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

/// Height for `rows` rows under `headers` section headers (+ padding), within the cap.
fn list_height(headers: usize, rows: usize) -> f32 {
    let content = headers as f32 * HEADER_H + rows.max(1) as f32 * ROW_H + 8.0;
    content.clamp(ROW_H + 8.0, POPOVER_MAX_H)
}

/// A row in a sectioned popover list.
#[derive(Clone, PartialEq)]
enum Row<T> {
    Header(&'static str),
    Item(usize, T),
}

fn sectioned<T: Clone, S: PartialEq + Copy>(
    items: &[T],
    section: impl Fn(&T) -> S,
    label: impl Fn(S) -> &'static str,
) -> Vec<Row<T>> {
    let mut out = Vec::new();
    let mut last: Option<S> = None;
    for (i, it) in items.iter().enumerate() {
        let s = section(it);
        if last != Some(s) {
            out.push(Row::Header(label(s)));
            last = Some(s);
        }
        out.push(Row::Item(i, it.clone()));
    }
    out
}

fn section_header(label: &'static str) -> impl IntoElement {
    view().h(px(HEADER_H)).px_2p5().justify_center().child(
        text(label)
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(ui::muted_fg),
    )
}

fn popover_card(test_id: &str, footer: &'static str, body: impl IntoElement) -> impl IntoElement {
    view()
        .test_id(test_id)
        .w_full()
        .rounded(px(10.0))
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::surface_bg)
        .shadow_md()
        .overflow_hidden()
        .child(body)
        .child(
            view()
                .flex_row()
                .items_center()
                .px_3()
                .h(px(26.0))
                .border_t_1()
                .border_color(ui::border_color)
                .bg(ui::card_bg)
                .child(text(footer).text_xs().text_color(ui::muted_fg)),
        )
}

/// `/` popover.
fn slash_popover(store: AppStore) -> impl IntoElement {
    let cands = computed(move || store.read_composer(DesktopAppState::slash_popover_candidates));
    let selected = computed(move || store.read_composer(DesktopAppState::slash_selected_index));
    let rows = computed(move || {
        cands.with(|c| sectioned(c, |c: &SlashCandidate| c.section, SlashSection::label))
    });
    let height = computed(move || {
        rows.with(|r| {
            let headers = r.iter().filter(|x| matches!(x, Row::Header(_))).count();
            list_height(headers, r.len() - headers)
        })
    });
    popover_card(
        "slash-popover",
        "↑↓ 选择 · Enter / Tab 确认 · Esc 关闭",
        scroll()
            .test_id("slash-popover-scroll")
            .h(move || px(height.get()))
            .flex_shrink_0()
            .child(
                view()
                    .p_1()
                    .child(when(
                        move || cands.with(Vec::is_empty),
                        || {
                            view().h(px(ROW_H)).px_2p5().justify_center().child(
                                text("没有匹配的命令或技能")
                                    .text_xs()
                                    .text_color(ui::muted_fg),
                            )
                        },
                    ))
                    .child(each(
                        rows,
                        |r: &Row<SlashCandidate>| match r {
                            Row::Header(l) => format!("h:{l}"),
                            Row::Item(i, c) => format!("{i}:{}:{:?}", c.name, c.section),
                        },
                        move |row, _| match row.get_untracked() {
                            Row::Header(label) => section_header(label).into_element(),
                            Row::Item(idx, cand) => slash_row(store, idx, cand, selected),
                        },
                    )),
            ),
    )
}

fn slash_row(
    store: AppStore,
    idx: usize,
    cand: SlashCandidate,
    selected: Memo<usize>,
) -> AnyElement {
    let tid = format!("slash-item-{}", sanitize_id(&cand.name));
    let name = format!("/{}", cand.name);
    let badge = cand.badge.clone();
    let has_badge = badge.is_some();
    let description = cand.description.clone();
    clickable_row(
        &tid,
        move || selected.get() == idx,
        move || store.apply_slash_candidate(cand.clone()),
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2p5()
            .h(px(ROW_H))
            .child(
                text(name)
                    .flex_shrink_0()
                    .text_sm()
                    .font_family("ui-monospace")
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ui::fg),
            )
            .child(when(
                move || has_badge,
                move || pill_badge(badge.clone().unwrap_or_default(), false),
            ))
            .child(
                text(description)
                    .flex_1()
                    .min_w(px(0.0))
                    .number_of_lines(1)
                    .text_xs()
                    .text_color(ui::muted_fg),
            ),
    )
    .into_element()
}

/// `@` popover.
fn mention_popover(store: AppStore) -> impl IntoElement {
    let cands = computed(move || store.read_composer(DesktopAppState::mention_popover_candidates));
    let selected = computed(move || store.read_composer(DesktopAppState::mention_selected_index));
    let kb_loading = computed(move || store.read_composer(|app| app.assist.mention_kb_loading));
    let has_root = computed(move || store.read(|app| app.workspace_root().is_some()));
    let rows = computed(move || {
        cands.with(|c| sectioned(c, |c: &MentionCandidate| c.section, MentionSection::label))
    });
    let height = computed(move || {
        rows.with(|r| {
            let headers = r.iter().filter(|x| matches!(x, Row::Header(_))).count();
            list_height(headers, r.len() - headers)
        })
    });
    let head = view()
        .flex_row()
        .items_center()
        .justify_between()
        .px_3()
        .h(px(28.0))
        .border_b_1()
        .border_color(ui::border_color)
        .child(
            text(move || {
                SharedString::from(if kb_loading.get() {
                    "引用文件或知识库 · 正在搜知识库…"
                } else if has_root.get() {
                    "引用文件或知识库"
                } else {
                    "引用知识库（本机没有这个上下文的目录）"
                })
            })
            .text_xs()
            .text_color(ui::muted_fg),
        )
        .child(icon_button(
            "mention-refresh-btn",
            Icon::Refresh,
            "重新扫描工作区文件",
            || false,
            || false,
            move || store.refresh_workspace_files(),
        ));
    let list = scroll()
        .test_id("mention-popover-scroll")
        .h(move || px(height.get()))
        .flex_shrink_0()
        .child(
            view()
                .p_1()
                .child(when(
                    move || cands.with(Vec::is_empty),
                    || {
                        view().h(px(ROW_H)).px_2p5().justify_center().child(
                            text("没有匹配的文件或知识库条目")
                                .text_xs()
                                .text_color(ui::muted_fg),
                        )
                    },
                ))
                .child(each(
                    rows,
                    |r: &Row<MentionCandidate>| match r {
                        Row::Header(l) => format!("h:{l}"),
                        Row::Item(i, c) => format!("{i}:{}", c.mention.key()),
                    },
                    move |row, _| match row.get_untracked() {
                        Row::Header(label) => section_header(label).into_element(),
                        Row::Item(idx, cand) => mention_row(store, idx, cand, selected),
                    },
                )),
        );
    popover_card(
        "mention-popover",
        "↑↓ 选择 · Enter / Tab 引用 · Esc 关闭 · 2 字起搜知识库",
        view().child(head).child(list),
    )
}

fn mention_row(
    store: AppStore,
    idx: usize,
    cand: MentionCandidate,
    selected: Memo<usize>,
) -> AnyElement {
    let tid = format!("mention-item-{idx}");
    let title = cand.title.clone();
    let detail = cand.detail.clone();
    let badge = cand.badge.clone();
    let mention = cand.mention.clone();
    clickable_row(
        &tid,
        move || selected.get() == idx,
        move || store.apply_mention_candidate(mention.clone()),
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2p5()
            .h(px(ROW_H))
            .child(
                text(title)
                    .flex_shrink_0()
                    .max_w(px(320.0))
                    .number_of_lines(1)
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ui::fg),
            )
            .child(
                text(detail)
                    .flex_1()
                    .min_w(px(0.0))
                    .number_of_lines(1)
                    .text_xs()
                    .text_color(ui::muted_fg),
            )
            .child(pill_badge(badge, false)),
    )
    .into_element()
}

/// The `ctx` popover: usage, `/compact`, handoff.
fn context_popover(store: AppStore) -> impl IntoElement {
    let meter = computed(move || store.read(DesktopAppState::active_context_meter));
    let tone_color = move || match meter.get().tone {
        ContextTone::Normal => ui::fg(),
        ContextTone::Warn => ui::status_pending_color(),
        ContextTone::Danger => ui::status_danger_color(),
    };
    view()
        .test_id("context-popover")
        .w_full()
        .p_3()
        .gap_2p5()
        .rounded(px(10.0))
        .border_1()
        .border_color(ui::border_color)
        .bg(ui::surface_bg)
        .shadow_md()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("上下文窗口")
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg),
                )
                .child(
                    text(move || SharedString::from(meter.get().detail()))
                        .test_id("context-detail")
                        .text_xs()
                        .tabular_nums()
                        .text_color(ui::muted_fg),
                ),
        )
        .child(
            view()
                .w_full()
                .h(px(6.0))
                .rounded_full()
                .bg(ui::muted_bg)
                .overflow_hidden()
                .child(
                    view()
                        .h(px(6.0))
                        .rounded_full()
                        .w(move || relative(f32::from(meter.get().percent.unwrap_or(0)) / 100.0))
                        .bg(tone_color),
                ),
        )
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(action_button(
                    "context-compact-btn",
                    move || {
                        SharedString::from(if store.read(|app| app.assist.compacting) {
                            "正在压缩…"
                        } else {
                            "立即压缩上下文 (/compact)"
                        })
                    },
                    false,
                    move || !store.read(DesktopAppState::can_compact_active_thread),
                    move || store.compact_active_thread(),
                ))
                .child(action_button(
                    "context-handoff-btn",
                    "交接到干净新线程 (Handoff)",
                    false,
                    move || store.read(|app| app.is_unpaired() || app.active_thread().is_none()),
                    move || store.handoff_active_thread(),
                )),
        )
}

/// Popovers above the visible composer, plus their keys while one is open (`↑ ↓ Tab`; `Enter`
/// goes through the field's submit, `Esc` through the workbench). Keys stand down mid-IME.
pub(crate) fn assist_popovers(store: AppStore) -> impl IntoElement {
    let slash_open = computed(move || store.read_composer(DesktopAppState::slash_popover_open));
    let mention_open = computed(move || store.read_composer(DesktopAppState::mention_popover_open));
    let context_open = computed(move || {
        store.read(|app| app.context_popover_open() && app.assist_target() == AssistTarget::Lane)
    });
    view()
        .w_full()
        .max_w(px(800.0))
        .gap_1p5()
        .child(when(
            move || slash_open.get() || mention_open.get(),
            move || {
                // Bound only while a popover is mounted, so arrows move carets everywhere else.
                for (key, delta) in [("up", -1_isize), ("down", 1)] {
                    on_key_with(
                        key,
                        KeyOptions {
                            when: When::Always,
                            repeat: true,
                            ..Default::default()
                        },
                        move |_| store.move_assist_selection(delta),
                    );
                }
                on_key_with(
                    "tab",
                    KeyOptions {
                        when: When::Always,
                        ..Default::default()
                    },
                    move |_| {
                        store.confirm_assist_popover();
                    },
                );
                view()
            },
        ))
        .child(when(
            move || context_open.get(),
            move || context_popover(store),
        ))
        .child(when(move || slash_open.get(), move || slash_popover(store)))
        .child(when(
            move || mention_open.get() && !slash_open.get(),
            move || mention_popover(store),
        ))
}

/// Removable `@` chips of the visible composer.
pub(crate) fn mention_chips(store: AppStore) -> impl IntoElement {
    let mentions = computed(move || {
        store.read(|app| {
            app.active_mentions()
                .iter()
                .cloned()
                .enumerate()
                .collect::<Vec<_>>()
        })
    });
    view().child(when(
        move || mentions.with(|m| !m.is_empty()),
        move || {
            view()
                .test_id("composer-mentions")
                .flex_row()
                .flex_wrap()
                .gap_1p5()
                .pb_1()
                .child(each(
                    mentions,
                    |(i, m): &(usize, ComposerMention)| format!("{i}:{}", m.key()),
                    move |pair, _| {
                        let (i, m) = pair.get_untracked();
                        view()
                            .test_id(&format!("composer-mention-chip-{i}"))
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .pl_2()
                            .pr_1()
                            .py_0p5()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(ui::border_color)
                            .bg(ui::accent_bg)
                            .child(
                                text(m.chip_label())
                                    .max_w(px(320.0))
                                    .number_of_lines(1)
                                    .text_xs()
                                    .font_family("ui-monospace")
                                    .text_color(ui::fg),
                            )
                            .child(
                                view()
                                    .test_id(&format!("composer-mention-remove-{i}"))
                                    .p_0p5()
                                    .role(AccessibilityRole::Button)
                                    .label("移除引用")
                                    .on_press(move || store.remove_composer_mention(i))
                                    .child(icon(Icon::Close, 12.0, ui::muted_fg)),
                            )
                    },
                ))
        },
    ))
}

/// The composer bar's `/` and `@` buttons.
pub(crate) fn assist_buttons(store: AppStore) -> impl IntoElement {
    let unpaired = move || store.read(DesktopAppState::is_unpaired);
    view()
        .flex_row()
        .items_center()
        .gap_0p5()
        .child(quiet_button_with_tooltip(
            "composer-skills-btn",
            "/",
            "技能与斜杠命令 (/)",
            move || store.read(DesktopAppState::slash_popover_open),
            unpaired,
            move || store.toggle_slash_popover(),
        ))
        .child(quiet_button_with_tooltip(
            "composer-mention-btn",
            "@",
            "引用文件或知识库 (@)",
            move || store.read(DesktopAppState::mention_popover_open),
            unpaired,
            move || store.toggle_mention_popover(),
        ))
}

/// The composer bar's `ctx` button: usage colored by tone, or a quiet `上下文` before the agent
/// reports, so `/compact` and handoff are always one click away.
pub(crate) fn context_button(store: AppStore) -> impl IntoElement {
    let meter = computed(move || store.read(DesktopAppState::active_context_meter));
    let open = computed(move || store.read(DesktopAppState::context_popover_open));
    let ink = move || match meter.get().tone {
        _ if meter.get().percent.is_none() => ui::muted_fg(),
        ContextTone::Normal => ui::muted_fg(),
        ContextTone::Warn => ui::status_pending_color(),
        ContextTone::Danger => ui::status_danger_color(),
    };
    view()
        .test_id("composer-context-btn")
        .role(AccessibilityRole::Button)
        .label("上下文用量、压缩与交接")
        .on_press(move || store.toggle_context_popover())
        .flex_row()
        .items_center()
        .gap_1()
        .h(px(28.0))
        .px_2()
        .flex_shrink_0()
        .rounded(px(6.0))
        .bg(move || {
            if open.get() {
                ui::accent_bg()
            } else {
                AdaptiveColor::rgb(0x000000, 0x000000).opacity(0.0)
            }
        })
        .hover(|s| s.bg(ui::accent_bg))
        .child(status_dot(ink))
        .child(
            text(move || SharedString::from(meter.get().button_label()))
                .text_xs()
                .tabular_nums()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink),
        )
}

// ---------------------------------------------------------------- Settings: `技能与 MCP`

fn skill_row(store: AppStore, skill: SkillEntry) -> impl IntoElement {
    let id = sanitize_id(&skill.name);
    let name = skill.name.clone();
    let path = skill.path.clone();
    view()
        .test_id(&format!("skill-row-{id}"))
        .flex_row()
        .items_center()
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
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text(format!("/{}", skill.name))
                                .text_sm()
                                .font_family("ui-monospace")
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::fg),
                        )
                        .child(pill_badge(skill_badge(&skill), false)),
                )
                .child(
                    text(if skill.description.is_empty() {
                        "（没有描述）".to_owned()
                    } else {
                        skill.description.clone()
                    })
                    .number_of_lines(2)
                    .text_xs()
                    .text_color(ui::muted_fg),
                )
                .child(
                    text(skill.path.clone())
                        .number_of_lines(1)
                        .text_xs()
                        .font_family("ui-monospace")
                        .text_color(ui::muted_fg),
                ),
        )
        .child(quiet_button(
            &format!("skill-copy-{id}"),
            "复制路径",
            || false,
            || false,
            move || store.copy_text(path.clone(), "技能路径"),
        ))
        .child(action_button(
            &format!("skill-use-{id}"),
            "使用",
            true,
            move || store.read(DesktopAppState::is_unpaired),
            move || store.use_skill(name.clone()),
        ))
}

fn mcp_row(server: McpServerSummary) -> impl IntoElement {
    let enabled = server.enabled;
    view()
        .test_id(&format!("mcp-row-{}", sanitize_id(&server.name)))
        .flex_row()
        .items_center()
        .gap_2()
        .py_1p5()
        .border_b_1()
        .border_color(ui::border_color)
        .child(
            text(server.name.clone())
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .font_family("ui-monospace")
                .text_color(ui::fg),
        )
        .child(pill_badge(server.transport.clone(), false))
        .child(status_dot(move || {
            if enabled {
                ui::status_online_color()
            } else {
                ui::muted_fg()
            }
        }))
        .child(
            text(if enabled { "已启用" } else { "已停用" })
                .text_xs()
                .text_color(ui::muted_fg),
        )
}

/// `技能与 MCP` tab of the settings modal.
pub(crate) fn skills_panel(store: AppStore) -> AnyElement {
    skills_panel_with_footer(store, None)
}

/// `技能与 MCP` scrollable panel with an optional trailing section rendered inside the same scroll
/// container (used by Settings → `技能与 MCP` to append the Browser MCP card without pinning it).
pub(crate) fn skills_panel_with_footer(store: AppStore, footer: Option<AnyElement>) -> AnyElement {
    let skills = computed(move || store.read(DesktopAppState::filtered_skills));
    let total =
        computed(move || store.read(|app| app.active_skills().map_or(0, |r| r.skills.len())));
    let servers = computed(move || {
        store.read(|app| {
            app.active_skills()
                .map(|r| r.mcp_servers.clone())
                .unwrap_or_default()
        })
    });
    let mut body = view()
        .px_5()
        .py_4()
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(section_label("本机技能 · 在输入框打 / 直接用"))
                .child(view().flex_1())
                .child(view().test_id("skills-modal-count").child(pill_badge(
                    move || SharedString::from(format!("{} 个技能", total.get())),
                    false,
                )))
                .child(icon_button(
                    "skills-modal-refresh",
                    Icon::Refresh,
                    "重新读取技能与 MCP",
                    move || store.read(|app| app.assist.skills_loading),
                    || false,
                    move || store.refresh_skills(),
                )),
        )
        .child(text_field(
            "skills-modal-search",
            "按名称、描述、来源筛选…",
            false,
            move || store.read(|app| app.assist.skills_filter.clone()),
            move |v: &str| store.set_skills_filter(v.to_owned()),
        ))
        .child(when(
            move || store.read(|app| app.assist.skills_error.is_some()),
            move || {
                text(move || {
                    store.read(|app| {
                        SharedString::from(app.assist.skills_error.clone().unwrap_or_default())
                    })
                })
                .test_id("skills-modal-fallback-note")
                .text_xs()
                .text_color(ui::status_pending_color)
            },
        ))
        .child(when(
            move || skills.with(Vec::is_empty),
            || empty_state("没有匹配的技能"),
        ))
        .child(view().child(each(
            skills,
            |s: &SkillEntry| format!("{}:{}", s.scope, s.name),
            move |s, _| skill_row(store, s.get_untracked()),
        )))
        .child(view().h(px(8.0)))
        .child(section_label("MCP 服务（只读）"))
        .child(when(
            move || servers.with(Vec::is_empty),
            || empty_state("没有配置 MCP 服务"),
        ))
        .child(view().child(each(
            servers,
            |m: &McpServerSummary| m.name.clone(),
            move |m, _| mcp_row(m.get_untracked()),
        )));
    if let Some(extra) = footer {
        body = body.child(extra);
    }
    scroll()
        .test_id("seat-modal-skills")
        .flex_1()
        .child(body)
        .into_element()
}
