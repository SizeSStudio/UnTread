//! `ut-app`: native client on `longbridge/nsh` (`docs/tech/12-rust-migration.md` §5).
//!
//! All nsh components go through `ui` (thin wrappers, stable ids); state lives in `ut_client`.

pub mod ui {
    //! Single wrapper boundary for nsh components (12 §5.3).
}

/// Wire version check before bootstrapping a window.
pub const fn can_boot_with_keystore(backend: ut_client::platform::KeystoreBackend) -> bool {
    ut_protocol::PROTOCOL_VERSION == 1 && backend.can_hold_device_key()
}
