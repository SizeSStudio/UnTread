//! S3 Five-Ring (`办 / 读 / 参 / 觉 / 改`) Overview view (stub seam for S3-F2).

use nsh_core::prelude::*;

use crate::store::AppStore;
use crate::ui;

pub(crate) fn five_rings_view(_store: AppStore) -> AnyElement {
    view()
        .test_id("five-rings-view")
        .flex_1()
        .p_6()
        .bg(ui::surface_bg)
        .child(
            text("五环视图")
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::fg),
        )
        .into_element()
}
