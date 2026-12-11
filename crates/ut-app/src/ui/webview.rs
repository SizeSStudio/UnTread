//! Sandboxed native `<WebView>` wrapper for right-hand `活页` HTML artifact preview (12 §5.1, §5.3, D26).
//!
//! Security boundary: calls `web_view_html(html, None)` and intentionally NEVER sets
//! `injected_java_script`, exposing zero JS bridge and zero access to app secrets.

use nsh_base::theme;
use nsh_core::prelude::*;

/// Renders a standalone HTML artifact inside an isolated native WebView container.
pub fn sandboxed_html_webview(html: impl IntoReactive<String>) -> impl IntoElement {
    view()
        .test_id("inspector-html-webview")
        .flex_1()
        .min_h(px(280.0))
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .overflow_hidden()
        .child(web_view_html(html, None).flex_1())
}
