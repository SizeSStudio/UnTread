//! `ut-platform`: OS-specific bridges isolating platform quirks from `ut-app` (`docs/tech/12-rust-migration.md` G5, G7, G8).
//!
//! Responsibilities:
//! - Hardware / OS keystore Ed25519 device signing (refusing plaintext fallback backends).
//! - Desktop native folder & file-path picker via `rfd` (bypassing `longbridge/nsh#4910`).
//! - Login-shell `$PATH` extraction on macOS/Linux GUI launches and Windows `PATHEXT` / `CREATE_BREAKAWAY_FROM_JOB` (`#4852`, `#3923`).
//! - Menu Bar `tray-icon` + `global-hotkey` quick-entry window and bundled local `ut-hub`/`ut-relay`/`ut-node` supervisor.
//! - Android `embed-android` JNI bridge (Keystore, `ACTION_SEND` Share Sheet, FCM, Health Connect, `onTrimMemory`).

/// Keystore backend classification; `PlaintextOrUnavailable` must always be rejected (`DESIGN §底`, `P-R6`).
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

/// Validates an external URL via `ut_client_core` before handing off to OS browser/handler (`PROTOCOL_VERSION` bound).
pub fn can_open_in_os_browser(url: &str) -> bool {
    ut_protocol::PROTOCOL_VERSION >= 1 && ut_client_core::is_safe_external_url(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plaintext_keystore_backend_is_refused() {
        assert!(!KeystoreBackend::PlaintextOrUnavailable.can_hold_device_key());
        assert!(KeystoreBackend::MacOsKeychain.can_hold_device_key());
        assert!(KeystoreBackend::AndroidHardwareKeystore.can_hold_device_key());
    }
}
