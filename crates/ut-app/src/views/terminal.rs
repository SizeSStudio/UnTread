//! S3 Embedded PTY Terminal Drawer (`⌘J`) view (stub seam for S3-F1).

use nsh_core::prelude::*;

use crate::store::AppStore;
use crate::ui;

pub(crate) fn terminal_drawer(store: AppStore) -> AnyElement {
    view()
        .test_id("terminal-drawer")
        .h(px(240.0))
        .w_full()
        .border_t_1()
        .border_color(ui::border_color)
        .bg(ui::sidebar_bg)
        .p_3()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            text("内置终端")
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::fg),
        )
        .child(ui::controls::quiet_button(
            "terminal-close-btn",
            "收起",
            || false,
            || false,
            move || store.close_terminal(),
        ))
        .into_element()
}
