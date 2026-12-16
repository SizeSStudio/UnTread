//! Thin `DiffView` wrapper over `nsh_base::diff_view` (12 §5.1, §5.3).

use nsh_base::{DiffLayout, diff_view, theme};
use nsh_core::prelude::*;
use ut_client::workbench::DiffViewMode;

/// Renders a read-only code diff with split/unified layout toggle.
pub fn code_diff_view(
    old_text: impl Fn() -> SharedString + Copy + 'static,
    new_text: impl Fn() -> SharedString + Copy + 'static,
    language: impl Fn() -> Option<SharedString> + Copy + 'static,
    mode: impl Fn() -> DiffViewMode + Copy + 'static,
) -> impl IntoElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .border_1()
        .border_color(move || theme().border)
        .rounded(move || theme().radius)
        .overflow_hidden()
        .child(
            diff_view()
                .test_id("diff-view")
                .old_value(move || Some(old_text()))
                .new_value(move || Some(new_text()))
                .language(language)
                .layout(move || match mode() {
                    DiffViewMode::Split => DiffLayout::Split,
                    DiffViewMode::Unified => DiffLayout::Unified,
                })
                .line_numbers(true)
                .background(true)
                .font_size(px(12.5))
                .line_height(px(19.0))
                .flex_1(),
        )
}
