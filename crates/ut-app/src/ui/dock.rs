//! Workbench split panes: `sidebar | stage` and `stage | 活页`, each split by a draggable divider.
//!
//! Was an `nsh_base::dock` area; its edge handle was a 1 pt line the owner could not find or grab,
//! and the `活页` sat in a plain row with no handle at all (live 12-13). The panes are fixed rows now,
//! and every divider is an `nsh_base` [`resize_handle`]: a 9 pt band straddling the boundary (the
//! resize cursor over all of it), drawing a 1 pt hairline that lights up while hovered or dragged.
//! The widths live in `DesktopAppState`, so they survive a route change and are unit-tested there.

use nsh_base::{ResizeHandleState, resize_handle};
use nsh_core::prelude::*;

use crate::ui;

/// A vertical divider between two panes: a zero-width slot at the boundary holding a straddling
/// [`resize_handle`]. `on_move` gets the pointer's offset since the press (right is positive);
/// `on_start` is the moment to remember the width the drag starts from.
pub fn pane_divider(
    test_id: &str,
    label: &'static str,
    on_start: impl Fn() + 'static,
    on_move: impl Fn(f32) + 'static,
) -> impl IntoElement {
    pane_divider_inner(test_id, label, false, on_start, on_move)
}

/// Same draggable boundary as [`pane_divider`], but hides its idle 1 pt hairline when paired with
/// a floating rounded pane (`Backdrop::Sidebar` on macOS) so no vertical line cuts past the curves.
pub fn floating_pane_divider(
    test_id: &str,
    label: &'static str,
    on_start: impl Fn() + 'static,
    on_move: impl Fn(f32) + 'static,
) -> impl IntoElement {
    pane_divider_inner(test_id, label, true, on_start, on_move)
}

fn pane_divider_inner(
    test_id: &str,
    label: &'static str,
    quiet_idle: bool,
    on_start: impl Fn() + 'static,
    on_move: impl Fn(f32) + 'static,
) -> impl IntoElement {
    let state = signal(ResizeHandleState::Idle);
    let lit = move || state.get() != ResizeHandleState::Idle;
    view()
        .test_id(test_id)
        .relative()
        .w(px(0.0))
        .h_full()
        .flex_shrink_0()
        // Above the panes on both sides: the band reaches 4 pt into each.
        .z_index(5)
        .child(
            resize_handle()
                .accessibility_label(label)
                .on_drag_start(on_start)
                .on_drag_move(move |by: &Points| on_move(by.0))
                .on_state_change(move |s: &ResizeHandleState| state.set(*s))
                .child(
                    view()
                        .h_full()
                        .w(move || px(if lit() { 2.0 } else { 1.0 }))
                        .bg(move || {
                            if lit() {
                                ui::primary_bg()
                            } else if quiet_idle {
                                AdaptiveColor::rgb(0x000000, 0x000000).opacity(0.0)
                            } else {
                                ui::border_color()
                            }
                        }),
                ),
        )
}

#[cfg(test)]
mod tests {
    use ut_client::app_state::{
        INSPECTOR_MIN_WIDTH, SIDEBAR_DEFAULT_WIDTH, SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH,
        clamp_inspector_width,
    };

    #[test]
    fn pane_ranges_match_the_brief() {
        assert_eq!(
            (SIDEBAR_MIN_WIDTH, SIDEBAR_DEFAULT_WIDTH, SIDEBAR_MAX_WIDTH),
            (200.0, 276.0, 440.0)
        );
        assert_eq!(clamp_inspector_width(10.0, 1000.0), INSPECTOR_MIN_WIDTH);
        assert_eq!(clamp_inspector_width(2000.0, 1000.0), 780.0);
        // A stage too narrow for the share still allows the minimum.
        assert_eq!(clamp_inspector_width(500.0, 300.0), INSPECTOR_MIN_WIDTH);
    }
}
