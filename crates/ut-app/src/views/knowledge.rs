//! S3 Knowledge Base Explorer view (stub in Wave A; replaced with full Knowledge UI in Wave B2).

use nsh_core::prelude::*;

use crate::store::AppStore;
use crate::ui;

pub(crate) fn knowledge_view(store: AppStore) -> impl IntoElement {
    let docs = computed(move || {
        store.read(|app| app.kb_overview.as_ref().map_or(0, |o| o.documents))
    });
    view()
        .test_id("knowledge-view")
        .flex_1()
        .p_6()
        .bg(ui::surface_bg)
        .child(
            text(move || SharedString::from(format!("知识库（{} 份文档）", docs.get())))
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::fg),
        )
}
