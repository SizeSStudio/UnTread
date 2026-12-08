//! `ut-app`: unified pure-Rust native client on `longbridge/nsh` (`docs/tech/12-rust-migration.md` G5–G9, Waves R3–R4).
//!
//! Structure follows `longbridge/nsh` `references/rust.md`:
//! - `ui`: single thin wrapper module around `nsh_base` / `nsh_core` primitives (explicit stable IDs on `<DockArea>` groups).
//! - Domain state lives entirely in `ut_client_core` and OS bridges in `ut_platform`.

pub mod ui {
    //! Single wrapper boundary for NSH components (`G5`); all views consume wrappers from here.

    /// Stable `<DockArea>` group identifiers required by Guardrail `G5` (`longbridge/nsh#4808`).
    pub const DOCK_GROUP_MAIN_CHAT: &str = "ut.dock.main-chat";
    pub const DOCK_GROUP_TERMINAL: &str = "ut.dock.terminal";
    pub const DOCK_GROUP_INSPECTOR: &str = "ut.dock.inspector";
}

/// Default initial workbench mode on launch (`DESIGN §触6.1`).
pub const fn default_launch_mode() -> ut_client_core::WorkbenchMode {
    ut_client_core::WorkbenchMode::Calm
}

/// Checks wire version and keystore readiness before bootstrapping the NSH window.
pub const fn can_boot_with_keystore(backend: ut_platform::KeystoreBackend) -> bool {
    ut_protocol::PROTOCOL_VERSION == 1 && backend.can_hold_device_key()
}
