//! `ut-client`: UI-independent client logic plus platform glue (`docs/tech/12-rust-migration.md` §5.3, §7).
//!
//! No nsh types here, so `cargo test -p ut-client` stays fast; `ut-app` renders on top.

pub mod app_state;
pub mod blob_spool;
pub mod chart_render;
pub mod connection;
pub mod diff_parser;
pub mod fake_hub;
mod fake_hub_folio;
#[cfg(any(target_os = "windows", target_os = "android"))]
mod ffi;
pub mod git_local;
pub mod hub_link;
pub mod keystore;
pub mod local_updater;
pub mod markdown_stream;
pub mod pairing;
pub mod platform;
pub mod preferences;
pub mod profile_store;
pub mod session;
pub mod store;
#[cfg(not(target_os = "android"))]
pub mod terminal;
pub mod transport;
pub mod workbench;
pub mod write_queue;

use serde::{Deserialize, Serialize};

/// Wire protocol version spoken by the client.
pub const CLIENT_PROTOCOL_VERSION: u32 = ut_protocol::PROTOCOL_VERSION;

/// Hub connection target profile (12 §7.2 G5 anti-split-brain: explicit selection, never silent auto-fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubProfileKind {
    /// Bundled local self-hosted `ut-hub` daemon on desktop.
    LocalSelfHosted,
    /// Remote 7x24 VPS `ut-hub` over Noise NK relay.
    RemoteCloud,
}

/// v0.30 external link disposition (`DESIGN §触6.8` D3/D14):
/// allows standard external URLs directly while blocking `javascript:`, unauthorized `file:`,
/// control characters, and option-injection strings starting with `-`.
pub fn is_safe_external_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.chars().any(char::is_control) {
        return false;
    }
    let Some((scheme, rest)) = trimmed.split_once(':') else {
        return false;
    };
    if rest.trim().is_empty() {
        return false;
    }
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "https" | "http" | "mailto"
    )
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
