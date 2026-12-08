//! `ut-app`: native client on `longbridge/nsh` (`docs/tech/12-rust-migration.md` §5).
//!
//! All nsh components go through `ui` (thin wrappers, stable ids); state lives in `ut_client`.

mod store;
pub mod ui;
mod views;
mod workbench;

use std::sync::atomic::{AtomicBool, Ordering};

use nsh_core::{element::desktop::window as app_window, prelude::*};

static DISABLE_OS_BROWSER_SPAWN: AtomicBool = AtomicBool::new(false);

/// Disables launching the external OS browser process during automated `Headless` UI tests.
pub fn disable_os_browser_spawn_for_tests() {
    DISABLE_OS_BROWSER_SPAWN.store(true, Ordering::Relaxed);
}

pub(crate) fn should_spawn_os_browser() -> bool {
    !DISABLE_OS_BROWSER_SPAWN.load(Ordering::Relaxed)
}

/// The app's UI set (`nsh.json` `"rust"`).
#[native_module("ut-app/native")]
fn native(registry: &mut Registry) {
    registry.assets(assets!());
    registry.register::<App>();
}

/// Root desktop component declared in `nsh.json` (`"root": "App"`).
///
/// Demo simulation buttons remain hidden unless `UT_DEMO_CONTROLS=1` is set in the environment.
#[component]
pub fn App() -> impl IntoElement {
    let show_demo = std::env::var_os("UT_DEMO_CONTROLS").is_some();
    app_window()
        .id("main")
        .title("UnTread")
        .content(move || workbench::workbench(show_demo))
}

/// Test/debug root with demo simulation buttons enabled behind the explicit demo switch.
#[component]
pub fn DemoControlsApp() -> impl IntoElement {
    app_window()
        .id("main")
        .title("UnTread")
        .content(|| workbench::workbench(true))
}

/// Wire version check before bootstrapping a window.
pub const fn can_boot_with_keystore(backend: ut_client::platform::KeystoreBackend) -> bool {
    ut_protocol::PROTOCOL_VERSION == 1 && backend.can_hold_device_key()
}
