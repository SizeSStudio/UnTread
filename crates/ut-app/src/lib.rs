//! `ut-app`: native client on `longbridge/nsh` (`docs/tech/12-rust-migration.md` §5).
//!
//! All nsh components go through `ui` (thin wrappers, stable ids); state lives in `ut_client`.

mod store;
pub mod ui;
mod views;
mod workbench;

use nsh_core::{element::desktop::window as app_window, prelude::*};

/// The app's UI set (`nsh.json` `"rust"`).
#[native_module("ut-app/native")]
fn native(registry: &mut Registry) {
    registry.assets(assets!());
    registry.register::<App>();
}

/// Root desktop component declared in `nsh.json` (`"root": "App"`).
#[component]
pub fn App() -> impl IntoElement {
    app_window()
        .id("main")
        .title("UnTread")
        .content(workbench::workbench)
}

/// Wire version check before bootstrapping a window.
pub const fn can_boot_with_keystore(backend: ut_client::platform::KeystoreBackend) -> bool {
    ut_protocol::PROTOCOL_VERSION == 1 && backend.can_hold_device_key()
}
