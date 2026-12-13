//! Unavoidable AppKit calls (workspace rule: FFI lives here, `#![allow(unsafe_code)]`, one SAFETY
//! comment per block).
#![allow(unsafe_code)]

/// Gives the app (and so every window frame that does not set its own, the main window's titlebar
/// included) the in-app Light / Dark choice. nsh's `set_color_scheme` re-themes the content view
/// and secondary windows but leaves the standalone main window's frame on the system appearance, so
/// a Dark app under a Light system kept a white titlebar.
#[cfg(target_os = "macos")]
pub(crate) fn sync_native_appearance(dark: bool) {
    use nsh_platform_macos::objc2::MainThreadMarker;
    use nsh_platform_macos::objc2_app_kit::{
        NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
    };
    // Off the main thread (headless tests) there is no AppKit app to theme.
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: immutable AppKit string constants, read once.
    let name = unsafe {
        if dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    let appearance = NSAppearance::appearanceNamed(name);
    NSApplication::sharedApplication(mtm).setAppearance(appearance.as_deref());
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn sync_native_appearance(_dark: bool) {}
