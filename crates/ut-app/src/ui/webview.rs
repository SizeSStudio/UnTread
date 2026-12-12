//! Native `<WebView>` wrapper for the right-hand `活页` HTML artifact preview (12 §5.1, §5.3, D26).
//!
//! The user explicitly accepted interactive and network-enabled artifact HTML on 2026-12-12.
//! This wrapper does not inject JavaScript, an IPC bridge, or app credentials, but it is not a
//! restrictive sandbox and does not disable the artifact's own JavaScript or network access.

use nsh_base::theme;
use nsh_core::prelude::*;

/// Renders a standalone HTML artifact in the native WebView container.
///
/// No app-side JS bridge, IPC handler, or credential injection is provided. The artifact remains
/// free to use its own JavaScript and network features, as explicitly accepted by the user.
pub fn html_artifact_webview(html: impl IntoReactive<String>) -> impl IntoElement {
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
