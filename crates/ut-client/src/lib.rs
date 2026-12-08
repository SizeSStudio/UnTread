//! `ut-client`: UI-independent client logic plus platform glue (`docs/tech/12-rust-migration.md` §5.3, §7).
//!
//! No nsh types here, so `cargo test -p ut-client` stays fast; `ut-app` renders on top.

pub mod markdown_stream;
pub mod workbench;

/// Wire protocol version spoken by the client.
pub const CLIENT_PROTOCOL_VERSION: u32 = ut_protocol::PROTOCOL_VERSION;

/// Hub connection target profile (12 §7.2 G5 anti-split-brain: explicit selection, never silent auto-fallback).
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

pub mod platform {
    //! OS bridges: keystore (`keyring-core` stores), `rfd`, login-shell `$PATH`, tray/hotkey (12 §7).

    use std::path::PathBuf;

    /// Keystore backend classification; `PlaintextOrUnavailable` must always be rejected (device keys never in plaintext).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum KeystoreBackend {
        MacOsKeychain,
        WindowsDpapi,
        LinuxSecretService,
        AndroidHardwareKeystore,
        PlaintextOrUnavailable,
    }

    impl KeystoreBackend {
        /// Hardware or OS-encrypted backends only; plaintext disk fallbacks are strictly forbidden.
        pub const fn can_hold_device_key(self) -> bool {
            !matches!(self, Self::PlaintextOrUnavailable)
        }
    }

    /// Validates an external URL via `ut_client` before handing off to OS browser/handler (`PROTOCOL_VERSION` bound).
    pub fn can_open_in_os_browser(url: &str) -> bool {
        ut_protocol::PROTOCOL_VERSION >= 1 && crate::is_safe_external_url(url)
    }

    /// Opens the native OS directory picker via `rfd` (12 §5.3 workaround for upstream nsh #4910).
    ///
    /// On macOS, callers must invoke this on the main thread (e.g. via `nsh_core::prelude::run_on_main_thread`).
    pub fn pick_directory(title: &str) -> Option<PathBuf> {
        rfd::FileDialog::new().set_title(title).pick_folder()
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
