//! S3 Owner-Only Chart & `self/` Workspace view (stub seam for S3-F2).

use nsh_core::prelude::*;

use crate::store::AppStore;
use crate::ui;

pub(crate) fn chart_view(_store: AppStore) -> AnyElement {
    view()
        .test_id("chart-view")
        .flex_1()
        .p_6()
        .bg(ui::surface_bg)
        .child(
            text("命盘与自我档案")
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::fg),
        )
        .into_element()
}
