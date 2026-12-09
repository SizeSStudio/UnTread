//! Runs `ut-app` directly on the machine's native desktop backend (`cargo run -p ut-app`).

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn main() -> impl std::process::Termination {
    ut_app::ui::probe::mark_process_start();

    // G4: resolve and cache full desktop login-shell `$PATH` for child `Command::env("PATH", ...)`
    // without mutating the process environment via unsafe `set_var` (N11).
    let _ = ut_client::platform::apply_login_shell_path_to_process();

    // Register global desktop toggle hotkey (`⌘⇧U` / `Ctrl+Shift+U`) and wire `on_pressed` to
    // wake and focus the main window; ignore registration failures in headless sessions.
    let _hotkey_guard = ut_client::platform::GlobalHotkeyHandle::register_default_toggle()
        .ok()
        .inspect(|handle| {
            ut_client::platform::GlobalHotkeyHandle::on_pressed(
                handle.id,
                ut_app::trigger_hotkey_focus,
            );
        });

    let app_id = "com.untread.app";
    let theme = nsh_base::Theme::from_json(include_str!("../theme.json"))
        .expect("crates/ut-app/theme.json must be valid");
    platform::run_app(
        platform::AppSource::Rust(
            platform::Root::of::<ut_app::App>()
                .tokens(theme.into_tokens())
                .app_id(app_id),
        ),
        platform::AppOptions {
            title: "UnTread".to_owned(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            app_id: app_id.to_owned(),
            size: (1360, 820),
            ..Default::default()
        },
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
compile_error!("Run this binary on macOS, Windows or Linux; Android uses embed-android in S2.");
