//! S3 Cross-Project 5-Column Kanban Board view (stub seam for S3-F1).

use nsh_core::prelude::*;

use crate::store::AppStore;
use crate::ui;

pub(crate) fn board_view(_store: AppStore) -> AnyElement {
    view()
        .test_id("board-view")
        .flex_1()
        .p_6()
        .bg(ui::surface_bg)
        .child(
            text("跨项目看板")
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::fg),
        )
        .into_element()
}
