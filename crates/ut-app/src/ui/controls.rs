//! Thin wrappers over `nsh_base` controls and platform folder picker (`rfd`).
//!
//! Visual baseline (Direction A v8, 12 §5.1): quiet monochrome graphite surfaces, hairline borders,
//! strict semantic color restraint, readable typography, low word count.

use nsh_base::{ButtonElement, button, input, theme, tooltip};
use nsh_core::{
    element::{Composition, SubmitBehavior},
    prelude::*,
};

use super::{status_danger_color, status_danger_soft};

/// Primary or subtle secondary action button wrapped once with Direction A v8 styling.
pub fn action_button<L, D, P>(
    test_id: &str,
    label: L,
    primary: bool,
    disabled: D,
    on_press: P,
) -> impl IntoElement + use<L, D, P>
where
    L: IntoReactive<SharedString>,
    D: Fn() -> bool + 'static,
    P: Fn() + 'static,
{
    button()
        .test_id(test_id)
        .disabled(disabled)
        .on_press(on_press)
        .h_8()
        .px_3()
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .when(primary, |v| v.bg(move || theme().primary))
        .when(!primary, |v| {
            v.border_1()
                .border_color(move || theme().border)
                .bg(move || theme().background)
                .hover(|s| s.bg(move || theme().muted))
        })
        .active(|s| s.opacity(0.78))
        .disabled_style(|s| s.opacity(0.42))
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if primary {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

fn quiet_button_el<L, A, D, P>(
    test_id: &str,
    label: L,
    active: A,
    disabled: D,
    on_press: P,
) -> ButtonElement
where
    L: IntoReactive<SharedString>,
    A: Fn() -> bool + 'static,
    D: Fn() -> bool + 'static,
    P: Fn() + 'static,
{
    let active = computed(active);
    button()
        .test_id(test_id)
        .selected(active)
        .disabled(disabled)
        .on_press(on_press)
        .h_7()
        .px_2()
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().accent))
        .style_when(active, |s| s.bg(move || theme().accent))
        .active(|s| s.opacity(0.78))
        .disabled_style(|s| s.opacity(0.42))
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if active.get() {
                        theme().foreground
                    } else {
                        theme().muted_foreground
                    }
                }),
        )
}

/// Quiet unboxed ghost button for header actions, width presets, and secondary inspector triggers.
pub fn quiet_button<L, A, D, P>(
    test_id: &str,
    label: L,
    active: A,
    disabled: D,
    on_press: P,
) -> impl IntoElement + use<L, A, D, P>
where
    L: IntoReactive<SharedString>,
    A: Fn() -> bool + 'static,
    D: Fn() -> bool + 'static,
    P: Fn() + 'static,
{
    quiet_button_el(test_id, label, active, disabled, on_press)
}

/// Quiet unboxed ghost button with a hover/focus tooltip hint.
pub fn quiet_button_with_tooltip<L, T, A, D, P>(
    test_id: &str,
    label: L,
    hint: T,
    active: A,
    disabled: D,
    on_press: P,
) -> impl IntoElement + use<L, T, A, D, P>
where
    L: IntoReactive<SharedString>,
    T: IntoReactive<SharedString>,
    A: Fn() -> bool + 'static,
    D: Fn() -> bool + 'static,
    P: Fn() + 'static,
{
    quiet_button_el(test_id, label, active, disabled, on_press).tooltip(
        tooltip()
            .px_2()
            .py_1()
            .rounded(move || theme().radius)
            .border_1()
            .border_color(move || theme().border)
            .bg(move || theme().background)
            .child(text(hint).text_xs().text_color(move || theme().foreground)),
    )
}

/// Restrained red danger action button (e.g. outbox reject).
pub fn danger_button<L, D, P>(
    test_id: &str,
    label: L,
    disabled: D,
    on_press: P,
) -> impl IntoElement + use<L, D, P>
where
    L: IntoReactive<SharedString>,
    D: Fn() -> bool + 'static,
    P: Fn() + 'static,
{
    button()
        .test_id(test_id)
        .disabled(disabled)
        .on_press(on_press)
        .h_8()
        .px_3()
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(status_danger_soft))
        .active(|s| s.opacity(0.78))
        .disabled_style(|s| s.opacity(0.42))
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(status_danger_color),
        )
}

/// Compact bordered chip button (used for AI quick-revise prompts and filter pills).
pub fn chip_button<L, D, P>(
    test_id: &str,
    label: L,
    disabled: D,
    on_press: P,
) -> impl IntoElement + use<L, D, P>
where
    L: IntoReactive<SharedString>,
    D: Fn() -> bool + 'static,
    P: Fn() + 'static,
{
    button()
        .test_id(test_id)
        .disabled(disabled)
        .on_press(on_press)
        .h_6()
        .px_2()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .hover(|s| s.bg(move || theme().muted))
        .active(|s| s.opacity(0.75))
        .disabled_style(|s| s.opacity(0.42))
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
}

/// Horizontal tab button for switching project sections and segmented board views.
pub fn tab_button<L, S, P>(
    test_id: &str,
    label: L,
    selected: S,
    on_press: P,
) -> impl IntoElement + use<L, S, P>
where
    L: IntoReactive<SharedString>,
    S: Fn() -> bool + 'static,
    P: Fn() + 'static,
{
    let selected = computed(selected);
    button()
        .test_id(test_id)
        .selected(selected)
        .on_press(on_press)
        .h_7()
        .px_3()
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().muted))
        .style_when(selected, |s| s.bg(move || theme().accent))
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected.get() {
                        theme().foreground
                    } else {
                        theme().muted_foreground
                    }
                }),
        )
}

/// Selectable row used in lists (waiting queue, thread switcher).
pub fn sidebar_row<T, U, V, W>(
    test_id: &str,
    title: T,
    subtitle: U,
    selected: V,
    on_press: W,
) -> impl IntoElement + use<T, U, V, W>
where
    T: IntoReactive<SharedString>,
    U: IntoReactive<SharedString>,
    V: Fn() -> bool + 'static,
    W: Fn() + 'static,
{
    let selected = computed(selected);
    button()
        .test_id(test_id)
        .selected(selected)
        .on_press(on_press)
        .w(relative(1.0))
        .px_3()
        .py_2()
        .gap_0p5()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().accent))
        .style_when(selected, |s| s.bg(move || theme().accent))
        .child(
            text(title)
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .number_of_lines(1)
                .text_color(move || theme().foreground),
        )
        .child(
            text(subtitle)
                .text_xs()
                .number_of_lines(1)
                .text_color(move || theme().muted_foreground),
        )
}

/// Compact pill badge for status labels and counts.
pub fn pill_badge(label: impl IntoReactive<SharedString>, accent: bool) -> impl IntoElement {
    view()
        .px_2()
        .py_0p5()
        .rounded_full()
        .when(accent, |v| v.bg(move || theme().primary))
        .when(!accent, |v| v.bg(move || theme().muted))
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if accent {
                        theme().primary_foreground
                    } else {
                        theme().muted_foreground
                    }
                }),
        )
}

/// Restrained circular status dot (7pt).
pub fn status_dot(color: impl IntoReactive<AdaptiveColor>) -> impl IntoElement {
    view()
        .size(px(7.0))
        .rounded_full()
        .flex_shrink_0()
        .bg(color)
}

/// Short section header used in sidebar and overview panels.
pub fn section_label(label: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(label)
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().muted_foreground)
}

/// Thin text input wrapper for outbox draft editing, approval replies, and pairing inputs.
pub fn text_field<V, F>(
    test_id: &str,
    placeholder: &'static str,
    multiline: bool,
    value: V,
    on_change: F,
) -> impl IntoElement + use<V, F>
where
    V: IntoReactive<String>,
    F: Fn(&str) + 'static,
{
    input()
        .test_id(test_id)
        .multiline(multiline)
        .value(value)
        .placeholder(placeholder)
        .placeholder_color(|| color(theme().muted_foreground))
        .caret_color(|| color(theme().primary))
        .on_change(on_change)
        .w(relative(1.0))
        .min_h(if multiline { px(88.0) } else { px(34.0) })
        .px_3()
        .py_2()
        .text_sm()
        .line_height(px(21.0))
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .text_color(move || theme().foreground)
        .focus(|s| s.border_color(move || theme().ring))
}

/// Single-line input with CJK IME `composing` protection and Enter submit callback.
///
/// While `composing` is active, Enter does not submit prematurely so pinyin/kana selection is never
/// interrupted.
pub fn ime_input_field<V, D, FC, FS>(
    test_id: &str,
    placeholder: &'static str,
    disabled: D,
    value: V,
    on_change: FC,
    on_submit: FS,
) -> impl IntoElement + use<V, D, FC, FS>
where
    V: IntoReactive<String>,
    D: Fn() -> bool + 'static,
    FC: Fn(&str) + 'static,
    FS: Fn(&str) + 'static,
{
    let composing = signal(false);
    input()
        .test_id(test_id)
        .disabled(disabled)
        .multiline(false)
        .submit_behavior(SubmitBehavior::Submit)
        .value(value)
        .placeholder(placeholder)
        .placeholder_color(|| color(theme().muted_foreground))
        .caret_color(|| color(theme().primary))
        .on_composition_change(move |comp: &Composition| {
            composing.set(comp.composing);
        })
        .on_change(move |val: &str| {
            // `nsh_core::Input::on_change` fires only for committed text (and before the
            // trailing `on_composition_change(false)` on IME commit), so forward it directly.
            on_change(val);
        })
        .on_submit(move |val: &str| {
            if !composing.get_untracked() {
                on_submit(val);
            }
        })
        .flex_1()
        .min_w(px(0.0))
        .h_8()
        .px_2p5()
        .text_xs()
        .line_height(px(18.0))
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .text_color(move || theme().foreground)
        .focus(|s| s.border_color(move || theme().ring))
}

/// Accessible clickable container row built over `nsh_base::button` with subtle hover/selected states.
pub fn clickable_row<S, P, C>(
    test_id: &str,
    selected: S,
    on_press: P,
    content: C,
) -> impl IntoElement + use<S, P, C>
where
    S: Fn() -> bool + 'static,
    P: Fn() + 'static,
    C: IntoElement,
{
    let selected = computed(selected);
    button()
        .test_id(test_id)
        .selected(selected)
        .on_press(on_press)
        .w(relative(1.0))
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().accent))
        .style_when(selected, |s| s.bg(move || theme().accent))
        .active(|s| s.opacity(0.85))
        .child(content)
}

/// Rounded filter pill (timeline filters, composer intent, note category): ink when selected,
/// hairline-outlined stone otherwise.
pub fn filter_pill<L, S, P>(
    test_id: &str,
    label: L,
    selected: S,
    on_press: P,
) -> impl IntoElement + use<L, S, P>
where
    L: IntoReactive<SharedString>,
    S: Fn() -> bool + 'static,
    P: Fn() + 'static,
{
    let selected = computed(selected);
    button()
        .test_id(test_id)
        .selected(selected)
        .on_press(on_press)
        .h_7()
        .px_3()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(move || {
            if selected.get() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if selected.get() {
                theme().primary
            } else {
                theme().background
            }
        })
        .hover(|s| s.opacity(0.88))
        .active(|s| s.opacity(0.78))
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .tabular_nums()
                .text_color(move || {
                    if selected.get() {
                        theme().primary_foreground
                    } else {
                        theme().muted_foreground
                    }
                }),
        )
}

/// Editorial section heading (`待你定夺`, `现状判断`, `事件时间线` …).
pub fn section_heading(label: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(label)
        .text_base()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().foreground)
}

/// Small stone eyebrow / meta line with tabular numerals (dates, counts, times).
pub fn eyebrow_text(label: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(label)
        .text_xs()
        .tabular_nums()
        .text_color(move || theme().muted_foreground)
}

/// Seven-day activity micro-bars (oldest first). Empty days show a hairline stub, today is ink.
pub fn activity_strip<V>(test_id: &str, values: V) -> impl IntoElement + use<V>
where
    V: Fn() -> Vec<u16> + 'static,
{
    let values = computed(values);
    view()
        .test_id(test_id)
        .flex_row()
        .items_end()
        .gap(px(3.0))
        .h(px(18.0))
        .flex_shrink_0()
        .children((0..7usize).map(move |idx| {
            let level = move || {
                values.with(|v| {
                    let max = v.iter().copied().max().unwrap_or(0).max(1);
                    let n = v.get(idx).copied().unwrap_or(0);
                    (n, max)
                })
            };
            view()
                .w(px(4.0))
                .rounded(px(1.0))
                .h(move || {
                    let (n, max) = level();
                    if n == 0 {
                        px(2.0)
                    } else {
                        px(5.0 + 13.0 * f32::from(n) / f32::from(max))
                    }
                })
                .bg(move || {
                    let (n, _) = level();
                    if n == 0 {
                        theme().border
                    } else if idx == 6 {
                        theme().foreground
                    } else {
                        theme().muted_foreground
                    }
                })
        }))
}

/// Clickable list row with a crisp left semantic accent bar (decision queue, pending outbox).
pub fn accent_row<A, S, P, C>(
    test_id: &str,
    accent: A,
    selected: S,
    on_press: P,
    content: C,
) -> impl IntoElement + use<A, S, P, C>
where
    A: Fn() -> AdaptiveColor + 'static,
    S: Fn() -> bool + 'static,
    P: Fn() + 'static,
    C: IntoElement,
{
    let selected = computed(selected);
    button()
        .test_id(test_id)
        .selected(selected)
        .on_press(on_press)
        .w(relative(1.0))
        .flex_row()
        .items_stretch()
        .border_l(px(3.0))
        .border_l_color(accent)
        .hover(|s| s.bg(move || theme().accent))
        .style_when(selected, |s| s.bg(move || theme().accent))
        .active(|s| s.opacity(0.85))
        .child(content)
}

/// Simple empty state block with concise factual text.
pub fn empty_state(label: &'static str) -> impl IntoElement {
    view().p_6().items_center().justify_center().child(
        text(label)
            .text_sm()
            .text_color(move || theme().muted_foreground),
    )
}

/// Invokes `rfd` folder picker on the platform main thread (required by AppKit `NSOpenPanel` on macOS)
/// and delivers the chosen path back on the engine thread.
pub fn pick_directory_async(title: &'static str, on_picked: impl FnOnce(String) + 'static) {
    spawn(async move {
        let picked = run_on_main_thread(move || {
            ut_client::platform::pick_directory(title).map(|p| p.display().to_string())
        })
        .await;
        if let Ok(Some(path)) = picked {
            on_picked(path);
        }
    });
}
