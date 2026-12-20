//! Thin wrappers over `nsh_base` controls and platform folder picker (`rfd`).
//!
//! Visual baseline (Direction A v8, 12 §5.1): quiet monochrome graphite surfaces, hairline borders,
//! strict semantic color restraint, readable typography, low word count.

use nsh_base::{
    ButtonElement, SelectEntry, SelectItem, SheetEvent, button, input, select, sheet, tab, tabs,
    theme, tooltip,
};
use nsh_core::{
    element::{Composition, IntoTooltip, SubmitBehavior},
    geometry::Axis,
    platform::Os,
    prelude::*,
};

use super::icons::{Icon, icon};
use super::tokens;
use super::{status_danger_color, status_danger_soft};

/// Quiet hover hint (`nsh_base::tooltip`) shared by icon buttons and the activity strip.
pub fn hint_tooltip(hint: impl IntoReactive<SharedString>) -> impl IntoTooltip {
    tooltip()
        .px_2()
        .py_1()
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .child(text(hint).text_xs().text_color(move || theme().foreground))
}

/// Square quiet icon button (v8 `icon-btn`) with a hover hint that doubles as its accessible name.
pub fn icon_button<A, D, P>(
    test_id: &str,
    glyph: Icon,
    hint: &'static str,
    active: A,
    disabled: D,
    on_press: P,
) -> impl IntoElement + use<A, D, P>
where
    A: Fn() -> bool + 'static,
    D: Fn() -> bool + 'static,
    P: Fn() + 'static,
{
    let active = computed(active);
    button()
        .test_id(test_id)
        .accessibility_label(hint)
        .selected(active)
        .disabled(disabled)
        .on_press(on_press)
        .size(px(if tokens::is_touch() { 34.0 } else { 28.0 }))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(px(tokens::CORNER_ICON))
        .border_curve(BorderCurve::Continuous)
        .hover(|s| s.bg(move || theme().accent))
        .style_when(active, |s| s.bg(move || theme().accent))
        .active(|s| s.opacity(0.78))
        .disabled_style(|s| s.opacity(0.42))
        .child(icon(glyph, 15.0, move || {
            if active.get() {
                theme().foreground
            } else {
                theme().muted_foreground
            }
        }))
        .tooltip(hint_tooltip(hint))
}

/// Keep focus, dismissal and positioning in the same native popup on desktop and touch.
pub fn anchored_panel<O, F, T, C>(open: O, change: F, trigger: T, content: C) -> impl IntoElement
where
    O: Fn() -> bool + 'static,
    F: Fn(bool) + 'static,
    T: IntoElement,
    C: IntoElement,
{
    let fade = (!reduce_motion()).then(|| SharedString::from("opacity-0"));
    nsh_base::popover()
        .open(move || Some(open()))
        .on_open_change(move |event: &nsh_base::PopoverEvent| {
            if let nsh_base::PopoverEvent::OpenChange(next, _) = event { change(*next); }
        })
        .offset(px(4.0)).margin(px(8.0))
        .popup_class("bg-background border border-border rounded-lg shadow-md transition-opacity duration-100")
        .popup_starting_class(fade.clone()).popup_ending_class(fade)
        .trigger(trigger).child(content)
}

pub fn more_actions<C: IntoElement>(test_id: &str, content: C) -> impl IntoElement + use<C> {
    let open = signal(false);
    anchored_panel(
        move || open.get(),
        move |next| open.set(next),
        view()
            .test_id(test_id)
            .role(AccessibilityRole::Button)
            .label("更多操作")
            .focusable(true)
            .size(tokens::control_height())
            .items_center()
            .justify_center()
            .rounded(px(tokens::CORNER_CONTROL))
            .hover(|s| s.bg(move || theme().accent))
            .active(|s| s.opacity(0.75))
            .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
            .child(icon(Icon::More, 16.0, move || theme().muted_foreground)),
        view().p_1().child(content),
    )
}

pub fn disclosure<O: Fn() -> bool + 'static, C: IntoElement, H: IntoElement>(
    open: O,
    header: H,
    content: C,
) -> impl IntoElement {
    nsh_base::collapsible()
        .open(open)
        .reveal(true)
        .content(content)
        .child(header)
}

/// Keep the press target, spoken state and reveal bound to the same signal.
pub fn disclosure_row<C: IntoElement>(
    id: &str,
    label: &'static str,
    content: C,
) -> impl IntoElement + use<C> {
    let open = signal(false);
    disclosure(
        move || open.get(),
        view()
            .test_id(id)
            .role(AccessibilityRole::Button)
            .focusable(true)
            .label(label)
            .accessibility_state(move || AccessibilityState {
                expanded: Some(open.get()),
                ..Default::default()
            })
            .on_press(move || open.update(|v| *v = !*v))
            .min_h(tokens::control_height())
            .flex_row()
            .items_center()
            .gap_1p5()
            .rounded(px(tokens::CORNER_CONTROL))
            .hover(|s| s.bg(move || theme().accent))
            .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
            .active(|s| s.opacity(0.78))
            .child(
                when(
                    move || open.get(),
                    || icon(Icon::ChevronDown, 13.0, super::muted_fg),
                )
                .otherwise(|| icon(Icon::ChevronRight, 13.0, super::muted_fg)),
            )
            .child(text(label).text_sm().text_color(super::muted_fg)),
        content,
    )
}

/// Visual weight of an [`icon_label_button`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonTone {
    Quiet,
    Danger,
    Primary,
}

/// Compact icon + word button (`停止`, `插话`, `继续本轮`, `进度`, `Diff`); a non-empty `hint`
/// shows on hover (shortcuts such as `⌘\\`).
#[allow(clippy::too_many_arguments)]
pub fn icon_label_button<L, A, D, P>(
    test_id: &str,
    glyph: Icon,
    label: L,
    hint: &'static str,
    tone: ButtonTone,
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
    let active = computed(active);
    let ink = move || match tone {
        ButtonTone::Danger => status_danger_color(),
        ButtonTone::Primary => theme().primary_foreground,
        ButtonTone::Quiet if active.get() => theme().foreground,
        ButtonTone::Quiet => theme().muted_foreground,
    };
    button()
        .test_id(test_id)
        .selected(active)
        .disabled(disabled)
        .on_press(on_press)
        .h(tokens::control_height())
        .px_2()
        .gap_1()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(px(tokens::CORNER_CONTROL))
        .border_curve(BorderCurve::Continuous)
        .when(tone == ButtonTone::Primary, |v| {
            v.px_3().bg(move || theme().primary)
        })
        .when(tone == ButtonTone::Danger, |v| {
            v.hover(|s| s.bg(status_danger_soft))
        })
        .when(tone == ButtonTone::Quiet, |v| {
            v.hover(|s| s.bg(move || theme().accent))
                .style_when(active, |s| s.bg(move || theme().accent))
        })
        .active(|s| s.opacity(0.78))
        .disabled_style(|s| s.opacity(0.42))
        .child(icon(glyph, 14.0, ink))
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink),
        )
        .when(!hint.is_empty(), |b| b.tooltip(hint_tooltip(hint)))
}

/// One row of a [`menu_select`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuOption {
    pub value: String,
    pub title: String,
    pub disabled: bool,
    /// Section header the row sits under (adjacent rows of a group share one).
    pub group: Option<String>,
}

impl MenuOption {
    pub fn new(value: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            title: title.into(),
            disabled: false,
            group: None,
        }
    }

    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }
}

/// Compact dropdown over `nsh_base::select` (v8 `quiet-select` / `model-pill`): a fixed-width
/// trigger showing `label` and an up-down chevron; the list pops over the page with grouped,
/// scrollable rows, so choosing never reflows the row it sits in. `value` marks the chosen row;
/// action menus pass `|| None` and act in `on_choose`.
#[allow(clippy::too_many_arguments)]
pub fn menu_select<L, I, V, D, C>(
    test_id: &str,
    a11y_label: &'static str,
    label: L,
    width: f32,
    items: I,
    value: V,
    disabled: D,
    on_choose: C,
) -> impl IntoElement + use<L, I, V, D, C>
where
    L: IntoReactive<SharedString>,
    I: Fn() -> Vec<MenuOption> + 'static,
    V: Fn() -> Option<String> + 'static,
    D: Fn() -> bool + 'static,
    C: Fn(&str) + 'static,
{
    let items = computed(move || {
        items()
            .into_iter()
            .map(|o| {
                let item = SelectItem::new(o.value, o.title).disabled(o.disabled);
                match o.group {
                    Some(g) => item.group(g),
                    None => item,
                }
            })
            .collect::<Vec<_>>()
    });
    let disabled = computed(disabled);
    select()
        .items(move || items.get())
        .value(move || value().map(SharedString::from))
        .disabled(move || disabled.get())
        .accessibility_label(a11y_label)
        .trigger(
            view()
                .test_id(test_id)
                .w(px(width))
                .h(px(28.0))
                .px_2()
                .gap_1()
                .flex_row()
                .items_center()
                .justify_between()
                .rounded(px(6.0))
                .border_1()
                .border_color(move || theme().border)
                .bg(move || theme().background)
                .hover(|s| s.bg(move || theme().accent))
                .child(
                    text(label)
                        .flex_1()
                        .min_w(px(0.0))
                        .number_of_lines(1)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().muted_foreground),
                )
                .child(icon(Icon::UpDown, 12.0, move || theme().muted_foreground)),
        )
        .popup_class(if test_id == "composer-agent-select" {
            "bg-background border border-border rounded-lg shadow-md p-1 min-w-72"
        } else {
            "bg-background border border-border rounded-lg shadow-md p-1 min-w-48"
        })
        .list_class("max-h-80")
        .item_class("rounded-md px-2.5 py-1.5 focus:bg-accent selected:bg-muted")
        .group_class("px-2.5 pt-2 pb-1")
        .render_item(|e: &SelectEntry| {
            text(e.title.clone())
                .text_xs()
                .number_of_lines(if e.disabled { 3 } else { 1 })
                .text_color(move || theme().foreground)
        })
        .on_change(move |v: &Option<SharedString>| {
            if let Some(v) = v {
                on_choose(v);
            }
        })
}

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
        .h(tokens::control_height())
        .px_2()
        .items_center()
        .justify_center()
        .rounded(px(tokens::CORNER_CONTROL))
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
    quiet_button_el(test_id, label, active, disabled, on_press).tooltip(hint_tooltip(hint))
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
        .h(tokens::control_height())
        .px_3()
        .items_center()
        .justify_center()
        .rounded(px(tokens::CORNER_CONTROL))
        .border_curve(BorderCurve::Continuous)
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
        .rounded(px(6.0))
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
    text_input(test_id, placeholder, multiline, value, on_change)
}

/// [`text_field`] that takes the focus as it appears (`编辑` on the project definition).
pub fn autofocus_text_field<V, F>(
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
    text_input(test_id, placeholder, multiline, value, on_change).auto_focus(true)
}

fn text_input<V, F>(
    test_id: &str,
    placeholder: &'static str,
    multiline: bool,
    value: V,
    on_change: F,
) -> nsh_core::element::Input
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
    ime_input(test_id, placeholder, disabled, value, on_change, on_submit)
}

/// [`ime_input_field`] carrying an explicit [`ElementRef`] without auto-focusing on mount.
pub fn ime_input_field_with_ref<V, D, FC, FS>(
    test_id: &str,
    placeholder: &'static str,
    input_ref: ElementRef,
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
    ime_input(test_id, placeholder, disabled, value, on_change, on_submit).element_ref(&input_ref)
}

/// [`ime_input_field`] that takes the focus as it appears, with a ref for focusing it again
/// (`⌘K`, `新建分组…`).
pub fn focused_ime_input_field<V, D, FC, FS>(
    test_id: &str,
    placeholder: &'static str,
    input_ref: ElementRef,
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
    let auto_focus = !(cfg!(target_os = "android") || os() == Os::Android);
    ime_input(test_id, placeholder, disabled, value, on_change, on_submit)
        .auto_focus(auto_focus)
        .element_ref(&input_ref)
}

fn ime_input<V, D, FC, FS>(
    test_id: &str,
    placeholder: &'static str,
    disabled: D,
    value: V,
    on_change: FC,
    on_submit: FS,
) -> nsh_core::element::Input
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
        .rounded(px(tokens::CORNER_ITEM))
        .border_curve(BorderCurve::Continuous)
        .hover(|s| s.bg(move || theme().accent))
        .style_when(selected, |s| s.bg(move || theme().accent))
        .transition_colors()
        .duration(if reduce_motion() { 0.0 } else { 100.0 })
        .ease_out()
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
        .active(|s| s.opacity(0.85))
        .child(content)
}

/// Pressable row with a hover hint (`在 Finder 中打开`), hint doubling as its accessible name.
pub fn hinted_row<P, C>(
    test_id: &str,
    hint: &'static str,
    on_press: P,
    content: C,
) -> impl IntoElement + use<P, C>
where
    P: Fn() + 'static,
    C: IntoElement,
{
    button()
        .test_id(test_id)
        .accessibility_label(hint)
        .on_press(on_press)
        .max_w(relative(1.0))
        .min_w(px(0.0))
        .overflow_hidden()
        .rounded(px(6.0))
        .hover(|s| s.opacity(0.8))
        .active(|s| s.opacity(0.7))
        .child(content)
        .tooltip(hint_tooltip(hint))
}

/// Quiet segmented tab (Direction A v8 `.seg-tab`, `shared.css` 6px ghost tabs) for timeline
/// filters, composer intents and board views: soft accent fill + ink when selected, transparent
/// stone otherwise.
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
        .h(px(if tokens::is_touch() { 32.0 } else { 28.0 }))
        .px_2p5()
        .items_center()
        .justify_center()
        .rounded(px(tokens::CORNER_CONTROL))
        .border_curve(BorderCurve::Continuous)
        .border_1()
        .border_color(move || {
            if selected.get() {
                theme().border
            } else {
                AdaptiveColor::rgb(0x000000, 0x000000).opacity(0.0)
            }
        })
        .bg(move || {
            if selected.get() {
                theme().accent
            } else {
                AdaptiveColor::rgb(0x000000, 0x000000).opacity(0.0)
            }
        })
        .hover(|s| s.bg(move || theme().muted))
        .active(|s| s.opacity(0.78))
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .tabular_nums()
                .text_color(move || {
                    if selected.get() {
                        theme().foreground
                    } else {
                        theme().muted_foreground
                    }
                }),
        )
}

/// Editorial section heading (`待你定夺`, `当前判断`, `事件时间线` …).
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
/// Each bar carries a hover hint (`12-07 周一 · 3 条动态` / `无动静`, v8 `renderSparkline`);
/// `today` is the local day index of the last bar.
pub fn activity_strip<V, T>(test_id: &str, values: V, today: T) -> impl IntoElement + use<V, T>
where
    V: Fn() -> Vec<u16> + 'static,
    T: Fn() -> i64 + 'static,
{
    let values = computed(values);
    let today = computed(today);
    let base = test_id.to_owned();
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
            let hint = move || {
                let day = today.get() - (6 - idx as i64);
                let (n, _) = level();
                SharedString::from(activity_day_hint(day, n))
            };
            // A 10pt-wide hit area so the hint is reachable; the bar itself stays 4pt.
            view()
                .test_id(&format!("{base}-day-{idx}"))
                .w(px(7.0))
                .h(px(18.0))
                .items_center()
                .justify_end()
                .label(hint)
                .child(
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
                        }),
                )
                .tooltip(hint_tooltip(hint))
        }))
}

/// `12-07 周一 · 3 条动态` (or `· 无动静`) for one bar of the activity strip.
pub fn activity_day_hint(day: i64, events: u16) -> String {
    const WEEKDAYS: [&str; 7] = ["周四", "周五", "周六", "周日", "周一", "周二", "周三"];
    let (_, m, d) = ut_client::app_state::civil_from_days(day);
    let weekday = WEEKDAYS[day.rem_euclid(7) as usize];
    if events == 0 {
        format!("{m:02}-{d:02} {weekday} · 无动静")
    } else {
        format!("{m:02}-{d:02} {weekday} · {events} 条动态")
    }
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
        .transition_colors()
        .duration(if reduce_motion() { 0.0 } else { 100.0 })
        .ease_out()
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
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

// ---------------------------------------------------------------- Settings primitives

/// Settings card (`huacnlee/noop` `SettingsGroup`): a quiet title over a hairline-free tinted
/// continuous-corner surface (`alpha(fg, 0.035)`) whose rows part with soft `0.5pt` hairlines.
pub fn settings_group(
    test_id: &str,
    title: &'static str,
    rows: Vec<AnyElement>,
) -> impl IntoElement + use<> {
    let mut card = view()
        .test_id(test_id)
        .w_full()
        .rounded(px(tokens::CORNER_GROUP))
        .border_curve(BorderCurve::Continuous)
        .bg(tokens::settings_card_fill)
        .overflow_hidden();
    for (idx, row) in rows.into_iter().enumerate() {
        if idx > 0 {
            card = card.child(view().h(px(0.5)).bg(tokens::settings_divider_color));
        }
        card = card.child(row);
    }
    view()
        .w_full()
        .gap_2()
        .when(!title.is_empty(), |v| {
            v.child(
                text(title)
                    .px_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().muted_foreground),
            )
        })
        .child(card)
}

/// One settings row: title and a calm one-line description on the left, the control on the right.
pub fn settings_row<T, D>(
    test_id: &str,
    title: T,
    description: D,
    control: impl IntoElement,
) -> AnyElement
where
    T: IntoReactive<SharedString>,
    D: IntoReactive<SharedString>,
{
    let is_mobile = tokens::is_touch();
    view()
        .test_id(test_id)
        .flex_row()
        .items_center()
        .justify_between()
        .style_when(is_mobile, |s| s.gap_3().px_3().min_h(px(60.0)))
        .style_when(!is_mobile, |s| s.gap_4().px_4().min_h(px(56.0)))
        .py_3()
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(title)
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(
                    text(description)
                        .text_xs()
                        .number_of_lines(2)
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_end()
                .gap_2()
                .flex_shrink_0()
                .child(control),
        )
        .into_element()
}

/// Pill switch (T3 Code `Switch`): a 48×32 pt hit target around a 36×20 track; ink track and a
/// knob on the right when on, hairline muted track with the knob on the left when off.
pub fn toggle_switch<C, T>(
    test_id: &str,
    a11y_label: &'static str,
    checked: C,
    on_toggle: T,
) -> impl IntoElement + use<C, T>
where
    C: Fn() -> bool + 'static,
    T: Fn(bool) + 'static,
{
    let checked = computed(checked);
    button()
        .test_id(test_id)
        .accessibility_label(a11y_label)
        .selected(checked)
        .on_press(move || on_toggle(!checked.get_untracked()))
        .w(px(48.0))
        .h(px(32.0))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .active(|s| s.opacity(0.85))
        .disabled_style(|s| s.opacity(0.42))
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
        .child(
            view()
                .w(px(36.0))
                .h(px(20.0))
                .px(px(2.0))
                .flex_row()
                .items_center()
                .rounded_full()
                .border_1()
                .border_color(move || {
                    if checked.get() {
                        theme().primary
                    } else {
                        theme().border
                    }
                })
                .bg(move || {
                    if checked.get() {
                        theme().primary
                    } else {
                        theme().muted
                    }
                })
                .style_when(checked, |s| s.justify_end())
                .child(
                    view()
                        .size(px(14.0))
                        .rounded_full()
                        .bg(move || {
                            if checked.get() {
                                theme().primary_foreground
                            } else {
                                theme().background
                            }
                        })
                        .shadow_sm(),
                ),
        )
}

/// Segmented control (`nsh_base::tabs` spring-animated thumb for single-row trays; wrapped
/// continuous-corner tray for 4+ options on narrow phones so multi-line options never clip).
/// Each segment's id is `{test_id}-{value}` and preserves `AccessibilityState.selected`.
pub fn segmented_control<S, C>(
    test_id: &str,
    options: Vec<(&'static str, &'static str)>,
    selected: S,
    on_select: C,
) -> AnyElement
where
    S: Fn() -> &'static str + 'static,
    C: Fn(&'static str) + Copy + 'static,
{
    let selected = computed(selected);
    let base = test_id.to_owned();
    let seg_h = tokens::segment_height();
    let use_spring_tabs = !tokens::is_touch() || options.len() <= 3;

    if use_spring_tabs {
        return tabs()
            .test_id(test_id)
            .orientation(Some(Axis::Horizontal))
            .indicator_style(|s| {
                s.top(px(2.0))
                    .bottom(px(2.0))
                    .rounded(px(tokens::CORNER_CONTROL))
                    .border_curve(BorderCurve::Continuous)
                    .bg(move || theme().background)
                    .shadow_sm()
            })
            .flex_row()
            .items_center()
            .max_w(relative(1.0))
            .gap_0p5()
            .p(px(2.0))
            .rounded(px(tokens::CORNER_ITEM))
            .border_curve(BorderCurve::Continuous)
            .border_1()
            .border_color(tokens::subtle_edge)
            .bg(move || theme().muted)
            .children(options.into_iter().map(move |(value, label)| {
                let is_on = computed(move || selected.get() == value);
                tab()
                    .test_id(&format!("{base}-{value}"))
                    .selected(is_on)
                    .on_press(move || on_select(value))
                    .h(seg_h)
                    .px_2p5()
                    .items_center()
                    .justify_center()
                    .rounded(px(tokens::CORNER_CONTROL))
                    .border_curve(BorderCurve::Continuous)
                    .hover(|s| s.opacity(0.9))
                    .active(|s| s.opacity(0.78))
                    .child(
                        text(label)
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .number_of_lines(1)
                            .text_color(move || {
                                if is_on.get() {
                                    theme().foreground
                                } else {
                                    theme().muted_foreground
                                }
                            }),
                    )
            }))
            .into_element();
    }

    view()
        .test_id(test_id)
        .flex_row()
        .flex_wrap()
        .items_center()
        .max_w(relative(1.0))
        .gap_0p5()
        .p(px(2.0))
        .rounded(px(tokens::CORNER_ITEM))
        .border_curve(BorderCurve::Continuous)
        .border_1()
        .border_color(tokens::subtle_edge)
        .bg(move || theme().muted)
        .children(options.into_iter().map(move |(value, label)| {
            let is_on = computed(move || selected.get() == value);
            button()
                .test_id(&format!("{base}-{value}"))
                .selected(is_on)
                .on_press(move || on_select(value))
                .h(seg_h)
                .px_2p5()
                .items_center()
                .justify_center()
                .rounded(px(tokens::CORNER_CONTROL))
                .border_curve(BorderCurve::Continuous)
                .hover(|s| s.opacity(0.9))
                .style_when(is_on, |s| s.bg(move || theme().background).shadow_sm())
                .active(|s| s.opacity(0.78))
                .child(
                    text(label)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .number_of_lines(1)
                        .text_color(move || {
                            if is_on.get() {
                                theme().foreground
                            } else {
                                theme().muted_foreground
                            }
                        }),
                )
        }))
        .into_element()
}

/// Native swipe-to-dismiss bottom sheet (`nsh_base::sheet`) with continuous top corners, drag
/// grabber, backdrop scrim, and safe-area insets for mobile `活页` & `3 秒随手记`.
pub fn bottom_sheet<O, C, E>(
    test_id: &'static str,
    a11y_label: &'static str,
    open: O,
    on_close: C,
    content: E,
) -> impl IntoElement + use<O, C, E>
where
    O: Fn() -> bool + 'static,
    C: Fn() + 'static,
    E: IntoElement,
{
    let on_close = std::rc::Rc::new(on_close);
    sheet()
        .open(move || Some(open()))
        .side(Placement::Bottom)
        .close_on_swipe(true)
        .close_on_escape(true)
        .close_on_backdrop_press(true)
        .grabber(true)
        .grabber_accessibility_label(Some(SharedString::from("下滑关闭")))
        .grabber_style(|s| {
            s.w(px(36.0))
                .h(px(4.0))
                .mt_2()
                .mb_1()
                .rounded_full()
                .self_center()
                .bg(move || theme().foreground.opacity(0.22))
        })
        .accessibility_label(Some(SharedString::from(a11y_label)))
        .backdrop_style(|s| s.bg(crate::ui::backdrop_color))
        .popup_style(|s| {
            s.w_full()
                .h(move || window().height - safe_area().top - px(8.0))
                .pb(move || safe_area().bottom)
                .rounded_tl(px(tokens::CORNER_SHEET))
                .rounded_tr(px(tokens::CORNER_SHEET))
                .border_curve(BorderCurve::Continuous)
                .bg(move || theme().background)
                .overflow_hidden()
        })
        .on_open_change(move |e: &SheetEvent| {
            if let SheetEvent::OpenChange(false, _) = e {
                on_close();
            }
        })
        .child(
            view()
                .test_id(test_id)
                .flex_1()
                .w_full()
                .min_h(px(0.0))
                .child(content),
        )
}

/// One crisp keycap (`⌘`, `K`, `Esc`).
fn keycap(key: String) -> impl IntoElement {
    view()
        .min_w(px(20.0))
        .h(px(20.0))
        .px_1p5()
        .items_center()
        .justify_center()
        .rounded(px(tokens::CORNER_KEY))
        .border_curve(BorderCurve::Continuous)
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().muted)
        .child(
            text(key)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .font_family("ui-monospace")
                .text_color(move || theme().foreground),
        )
}

/// Keyboard shortcut badge: `"⌘ K"` → two keycaps; `" / "` separates alternative chords
/// (`"Enter / ⌘ ↵"`).
pub fn kbd_badge(keys: &str) -> impl IntoElement {
    let mut row = view().flex_row().items_center().gap_1().flex_shrink_0();
    for (idx, chord) in keys.split(" / ").enumerate() {
        if idx > 0 {
            row = row.child(
                text("/")
                    .text_xs()
                    .text_color(move || theme().muted_foreground),
            );
        }
        for key in chord.split_whitespace() {
            row = row.child(keycap(key.to_owned()));
        }
    }
    row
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

/// Native multi-file picker (`rfd` on desktop; `ACTION_OPEN_DOCUMENT` via nsh on Android); nothing
/// is delivered when the user cancels.
pub fn pick_files_async(
    title: &'static str,
    on_picked: impl FnOnce(Vec<std::path::PathBuf>) + 'static,
) {
    #[cfg(target_os = "android")]
    {
        let _ = title;
        spawn(async move {
            let req = nsh_core::picker::FilePickRequest::new(true, 10)
                .max_size(ut_client::blob_spool::DEFAULT_MAX_ATTACHMENT_BYTES);
            let files = pick_files(req).await;
            if files.is_empty() {
                return;
            }
            let mut paths = Vec::new();
            let tmp_root = std::env::temp_dir().join("ut-picked");
            let _ = std::fs::create_dir_all(&tmp_root);
            for (idx, file) in files.into_iter().enumerate() {
                if file.status != nsh_core::picker::PickedStatus::Read {
                    continue;
                }
                let safe_name: String = file
                    .name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                let safe_name = if safe_name.is_empty() {
                    format!("attachment-{idx}")
                } else {
                    safe_name
                };
                let dest = tmp_root.join(format!("{}-{safe_name}", nsh_core::time::unix_ms()));
                if std::fs::write(&dest, file.data.bytes()).is_ok() {
                    paths.push(dest);
                }
            }
            if !paths.is_empty() {
                on_picked(paths);
            }
        });
    }
    #[cfg(not(target_os = "android"))]
    {
        spawn(async move {
            let picked = run_on_main_thread(move || ut_client::platform::pick_files(title)).await;
            if let Ok(paths) = picked
                && !paths.is_empty()
            {
                on_picked(paths);
            }
        });
    }
}
