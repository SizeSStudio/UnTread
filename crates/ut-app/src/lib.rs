//! `ut-app`: native client on `longbridge/nsh` (`docs/tech/12-rust-migration.md` §5).
//!
//! All nsh components go through `ui` (thin wrappers, stable ids); state lives in `ut_client`.

mod ffi;
mod mobile;
mod store;
pub mod ui;
mod views;
mod workbench;

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll, Waker};

use nsh_core::{
    desktop::{Backdrop, WindowAttributes},
    element::desktop::{current_window, window as app_window},
    platform::Os,
    prelude::*,
};

static DISABLE_OS_BROWSER_SPAWN: AtomicBool = AtomicBool::new(false);
static HOTKEY_FOCUS_GEN: AtomicU64 = AtomicU64::new(0);
static HOTKEY_WAKERS: Mutex<Vec<Waker>> = Mutex::new(Vec::new());

/// Explicit profile directory and keychain backend injected into [`App`] / [`DemoControlsApp`]
/// during tests so tests never touch the host's real profile path or real OS keychain.
pub struct StartupBackend {
    pub profile_store: Option<ut_client::profile_store::PairedProfileStore>,
    pub keystore: Result<ut_client::keystore::DeviceKeyStore, ut_client::keystore::KeystoreError>,
}

type StartupProvider = Box<dyn Fn() -> StartupBackend + Send + Sync>;
static STARTUP_PROVIDER: Mutex<Option<StartupProvider>> = Mutex::new(None);

/// Installs an isolated startup provider (TempDir profile store + in-memory keychain) for UI tests.
pub fn set_startup_provider_for_tests<F>(provider: F)
where
    F: Fn() -> StartupBackend + Send + Sync + 'static,
{
    let mut guard = STARTUP_PROVIDER.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(Box::new(provider));
}

/// Clears any startup provider previously installed by [`set_startup_provider_for_tests`].
pub fn clear_startup_provider_for_tests() {
    let mut guard = STARTUP_PROVIDER.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

pub(crate) fn create_startup_state() -> ut_client::app_state::DesktopAppState {
    let backend = {
        let guard = STARTUP_PROVIDER.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|provider| provider())
    };
    match backend {
        Some(b) => ut_client::app_state::DesktopAppState::startup_with(b.profile_store, b.keystore),
        None => ut_client::app_state::DesktopAppState::startup(),
    }
}

/// Disables launching the external OS browser process during automated `Headless` UI tests.
pub fn disable_os_browser_spawn_for_tests() {
    DISABLE_OS_BROWSER_SPAWN.store(true, Ordering::Relaxed);
}

pub(crate) fn should_spawn_os_browser() -> bool {
    !DISABLE_OS_BROWSER_SPAWN.load(Ordering::Relaxed)
}

/// Signals the desktop UI thread to show and focus the main window (wired to `GlobalHotkeyHandle::on_pressed`).
pub fn trigger_hotkey_focus() {
    HOTKEY_FOCUS_GEN.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut guard) = HOTKEY_WAKERS.lock() {
        for waker in guard.drain(..) {
            waker.wake();
        }
    }
}

pub(crate) fn current_hotkey_focus_gen() -> u64 {
    HOTKEY_FOCUS_GEN.load(Ordering::Acquire)
}

pub(crate) fn wait_for_hotkey_focus(seen: u64) -> HotkeyFocusFuture {
    HotkeyFocusFuture { seen }
}

pub(crate) struct HotkeyFocusFuture {
    seen: u64,
}

impl Future for HotkeyFocusFuture {
    type Output = u64;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<u64> {
        let cur = HOTKEY_FOCUS_GEN.load(Ordering::Acquire);
        if cur != self.seen {
            return Poll::Ready(cur);
        }
        if let Ok(mut guard) = HOTKEY_WAKERS.lock() {
            guard.push(cx.waker().clone());
        }
        let cur = HOTKEY_FOCUS_GEN.load(Ordering::Acquire);
        if cur != self.seen {
            Poll::Ready(cur)
        } else {
            Poll::Pending
        }
    }
}

/// The app's UI set (`nsh.json` `"rust"`).
#[native_module("ut-app/native")]
fn native(registry: &mut Registry) {
    registry.assets(assets!());
    registry.register::<App>();
}

/// Root component declared in `nsh.json` (`"root": "App"`).
///
/// Renders the mobile-first shell on Android (`12 §5.2`) and the desktop window workbench elsewhere.
/// Demo simulation buttons remain hidden unless `UT_DEMO_CONTROLS=1` is set in the environment.
#[component]
pub fn App() -> impl IntoElement {
    let show_demo = std::env::var_os("UT_DEMO_CONTROLS").is_some();
    if cfg!(target_os = "android") || os() == Os::Android {
        return mobile::mobile_shell(show_demo).into_element();
    }
    let is_macos = os() == Os::MacOs;
    let mut win = app_window().id("main").title("UnTread");
    if is_macos {
        // macOS native chat-app behavior (`huacnlee/noop`): a restrained window material + closing
        // the window hides to the menu bar tray instead of dropping the live hub connection.
        let mut attrs = WindowAttributes::default();
        // Keep the native titlebar and the content canvas on one stable window surface. The
        // sidebar still gets its own restrained tint inside the workbench below.
        attrs.backdrop = Some(Backdrop::Window);
        attrs.close_on_press = Some(false);
        win = win
            .attributes(attrs)
            .on_close_press(|_| current_window().hide());
    }
    win.content(move || workbench::workbench(show_demo))
        .into_element()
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
