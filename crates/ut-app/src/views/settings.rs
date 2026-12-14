//! Dedicated Settings workspace (stub in Wave A; replaced with full T3 Code-style Settings UI in Wave B1).

use nsh_core::prelude::*;

use crate::store::AppStore;
use crate::ui;

pub(crate) fn settings_view(store: AppStore) -> impl IntoElement {
    let label = computed(move || store.read(|app| app.settings_section.label()));
    view()
        .test_id("settings-view")
        .flex_1()
        .p_6()
        .bg(ui::surface_bg)
        .child(
            text(move || SharedString::from(format!("设置 · {}", label.get())))
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::fg),
        )
}
