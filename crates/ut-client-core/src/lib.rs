//! `ut-client-core`: pure domain logic shared across desktop & mobile (`docs/tech/12-rust-migration.md` Wave R3).
//!
//! Kept 100% independent of NSH UI types (`references/rust.md` & Guardrail `G6`) so `cargo test -p ut-client-core`
//! runs in milliseconds without initializing a window or graphics engine.

/// Wire protocol version spoken by `ut-client-core`.
pub const CLIENT_PROTOCOL_VERSION: u32 = ut_protocol::PROTOCOL_VERSION;

/// Workbench layout mode (`DESIGN §触6.1`, `⌘⇧A` toggle).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkbenchMode {
    /// Default companion conversation + top "等你 N" bar.
    Calm,
    /// Multi-pane `<DockArea>` engineering workbench (`<Terminal>`, `<Editor>`, `<DiffView>`, KB, `<WebView>`).
    Ade,
}

/// Hub connection target profile (`G10` anti-split-brain: explicit selection, never silent auto-fallback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubProfileKind {
    /// Bundled local self-hosted `ut-hub` daemon on desktop.
    LocalSelfHosted,
    /// Remote 7x24 VPS `ut-hub` over Noise NK relay.
    RemoteCloud,
}

/// v0.30 external link disposition (`DESIGN §触6.8` D14 refinement):
/// blocks dangerous pseudo-schemes without nagging confirmation popups on standard `https://` URLs.
pub fn is_safe_external_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some((scheme, _rest)) = trimmed.split_once(':') else {
        return false;
    };
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "https" | "http" | "mailto"
    )
}

pub mod markdown_stream {
    //! Guardrail `G9`: streaming incomplete-fence healer (replacing `remend`) and CJK bold delimiter normalizer.

    /// Closes an unclosed fenced code block at the tail of an in-flight streaming Markdown buffer
    /// so NSH `<TextView>` does not flicker between raw backticks and code blocks mid-token.
    pub fn heal_streaming_fences(chunked_md: &str) -> String {
        let mut fence_open = false;
        for line in chunked_md.lines() {
            if line.trim_start().starts_with("```") {
                fence_open = !fence_open;
            }
        }
        if fence_open {
            let mut out = String::with_capacity(chunked_md.len() + 5);
            out.push_str(chunked_md);
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("```");
            out
        } else {
            chunked_md.to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_filter_blocks_dangerous_schemes_and_allows_https() {
        assert!(is_safe_external_url("https://github.com/longbridge/nsh"));
        assert!(is_safe_external_url("mailto:ut@localhost"));
        assert!(!is_safe_external_url("javascript:alert(1)"));
        assert!(!is_safe_external_url("data:text/html,<script>"));
        assert!(!is_safe_external_url("file:///etc/passwd"));
    }

    #[test]
    fn streaming_fence_healer_closes_dangling_code_block() {
        let half = "请看这段代码：\n```rust\nfn main() {";
        let healed = markdown_stream::heal_streaming_fences(half);
        assert!(healed.ends_with("\n```"));
        assert_eq!(markdown_stream::heal_streaming_fences(&healed), healed);
    }
}
