//! `DockArea` wrapper over `nsh_base::dock` with stable `NodeId` invariants (12 §5.3 / #4808).

use nsh_base::{
    dock::{
        DockAreaLayout, DockLayout, DockNode, DockPanel, DockPlacement, DockRegion, DockTab,
        dock_area,
    },
    theme,
};
use nsh_core::prelude::*;

/// Panel key for the left project & thread sidebar.
pub const PANEL_SIDEBAR: &str = "sidebar";
/// Panel key for the active thread conversation & composer.
pub const PANEL_THREAD: &str = "thread";
/// Panel key for the code diff view.
pub const PANEL_DIFF: &str = "diff";

/// Builds the initial workbench dock layout where every `DockNode` carries a stable `NodeId`
/// (enforced by converting `DockLayout` via `PaneTree::from_layout`).
pub fn initial_workbench_layout() -> DockAreaLayout {
    let center = DockLayout::h_split()
        .child(DockLayout::tabs().panel(PANEL_THREAD), Some(px(540.0)))
        .child(DockLayout::tabs().panel(PANEL_DIFF), None);
    let mut left = DockRegion::new(DockLayout::tabs().panel(PANEL_SIDEBAR));
    left.size = Some(px(250.0));
    left.open = Some(true);
    left.collapsible = Some(true);

    DockAreaLayout::new(center).with_dock(DockPlacement::Left, left)
}

/// Checks recursively that every `DockNode` in the layout has an explicit stable `NodeId`
/// (guarding against upstream nsh #4808 layout churn).
pub fn all_dock_nodes_have_stable_ids(layout: &DockAreaLayout) -> bool {
    fn check_node(node: &DockNode) -> bool {
        if node.id().is_none() {
            return false;
        }
        match node {
            DockNode::Split { children, .. } => children.iter().all(check_node),
            DockNode::Tabs { .. } => true,
        }
    }

    let left_ok = layout
        .left
        .as_ref()
        .is_none_or(|region| check_node(&region.layout));
    let right_ok = layout
        .right
        .as_ref()
        .is_none_or(|region| check_node(&region.layout));
    let bottom_ok = layout
        .bottom
        .as_ref()
        .is_none_or(|region| check_node(&region.layout));

    check_node(&layout.center) && left_ok && right_ok && bottom_ok
}

fn tab_label(panel: &str) -> &'static str {
    match panel {
        PANEL_SIDEBAR => "项目与线程",
        PANEL_THREAD => "线程",
        PANEL_DIFF => "Diff 变更",
        _ => "面板",
    }
}

/// Controlled `DockArea` wrapper keeping node IDs stable across edits.
pub fn workspace_dock<F>(layout: Signal<DockAreaLayout>, render_panel: F) -> impl IntoElement
where
    F: Fn(&str) -> AnyElement + 'static,
{
    dock_area()
        .layout(move || layout.get())
        .on_layout_change(move |next: &DockAreaLayout| layout.set(next.clone()))
        .tab_bar_class("flex-row items-center h-9 px-2 gap-1 border-b border-border bg-card")
        .handle_class("bg-border")
        .render_tab(|tab: &DockTab| {
            let label = tab_label(tab.panel.as_str());
            let active = tab.active;
            view()
                .test_id(&format!("dock-tab-{}", tab.panel))
                .px_3()
                .py_1()
                .rounded_sm()
                .when(active, |v| v.bg(move || theme().muted))
                .child(
                    text(label)
                        .text_xs()
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(move || {
                            if active {
                                theme().foreground
                            } else {
                                theme().muted_foreground
                            }
                        }),
                )
        })
        .render_panel(move |panel: &DockPanel| render_panel(panel.id.as_str()))
        .render_empty(|_: &DockPlacement| {
            view().flex_1().items_center().justify_center().child(
                text("无面板")
                    .text_xs()
                    .text_color(move || theme().muted_foreground),
            )
        })
        .flex_1()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_dock_layout_assigns_stable_ids_to_every_node() {
        let layout = initial_workbench_layout();
        assert!(all_dock_nodes_have_stable_ids(&layout));
    }
}
