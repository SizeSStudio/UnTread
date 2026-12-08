//! Thin wrappers over `nsh_base` controls and platform folder picker (`rfd`).
//!
//! Visual baseline (12 §5.1): large readable typography, low word count, overview-first layout.

use nsh_base::{button, input, theme};
use nsh_core::prelude::*;

/// Primary or subtle action button wrapped once with UnTread styling.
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
        .h_9()
        .px_4()
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .when(primary, |v| v.bg(move || theme().primary))
        .when(!primary, |v| {
            v.border_1()
                .border_color(move || theme().border)
                .bg(move || theme().secondary)
        })
        .active(|s| s.opacity(0.75))
        .disabled_style(|s| s.opacity(0.45))
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
        .child(
            text(label)
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if primary {
                        theme().primary_foreground
                    } else {
                        theme().secondary_foreground
                    }
                }),
        )
}

/// Horizontal tab button for switching the 4 project sections (`线程 / 状态 / 发件箱 / 动作`).
pub fn tab_button(
    test_id: &str,
    label: impl IntoReactive<SharedString>,
    selected: impl Fn() -> bool + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let selected = computed(selected);
    button()
        .test_id(test_id)
        .selected(selected)
        .on_press(on_press)
        .h_9()
        .px_4()
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().muted))
        .style_when(selected, |s| s.bg(move || theme().primary))
        .child(
            text(label)
                .text_base()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected.get() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

/// Selectable row used in the left sidebar for global views, projects, and threads.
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
        .gap_1()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().accent))
        .style_when(selected, |s| s.bg(move || theme().accent))
        .child(
            text(title)
                .text_base()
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

/// Compact pill badge for status labels and waiting counts.
pub fn pill_badge(label: impl IntoReactive<SharedString>, accent: bool) -> impl IntoElement {
    view()
        .px_3()
        .py_1()
        .rounded_full()
        .when(accent, |v| v.bg(move || theme().primary))
        .when(!accent, |v| v.bg(move || theme().muted))
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || {
                    if accent {
                        theme().primary_foreground
                    } else {
                        theme().muted_foreground
                    }
                }),
        )
}

/// Short section header used in left rail and overview panels.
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
        .min_h(if multiline { px(76.0) } else { px(38.0) })
        .px_3()
        .py_2()
        .text_base()
        .line_height(px(22.0))
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .text_color(move || theme().foreground)
        .focus(|s| s.border_color(move || theme().ring))
}

/// Simple empty state block with concise factual text.
pub fn empty_state(label: &'static str) -> impl IntoElement {
    view().p_6().items_center().justify_center().child(
        text(label)
            .text_base()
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
