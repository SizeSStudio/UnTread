//! Runs `ut-app` directly on the machine's native desktop backend (`cargo run -p ut-app`).

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[derive(Debug, PartialEq, Eq)]
struct PairFromFileCli {
    path: std::path::PathBuf,
    device_name: Option<String>,
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    LaunchGui { ctl_socket: Option<std::path::PathBuf> },
    PairFromFile(PairFromFileCli),
    Error(String),
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
const CLI_USAGE: &str =
    "usage: ut-app [--ctl-socket <path>] | --pair-from-file <path> [--name <device-name>]";

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
const CLI_PAIRING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn parse_cli_args(args: impl IntoIterator<Item = std::ffi::OsString>) -> CliAction {
    let args: Vec<std::ffi::OsString> = args.into_iter().collect();
    let has_pair_flag = args.iter().any(|arg| {
        arg == "--pair-from-file"
            || arg
                .to_str()
                .is_some_and(|s| s.starts_with("--pair-from-file="))
    });
    if !has_pair_flag {
        let mut ctl_socket: Option<std::path::PathBuf> = None;
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if arg == "--ctl-socket" {
                let Some(val) = args.get(i + 1) else {
                    return CliAction::Error(format!(
                        "missing path for --ctl-socket ({CLI_USAGE})"
                    ));
                };
                if val.is_empty() || val.to_str().is_some_and(|s| s.starts_with('-')) {
                    return CliAction::Error(format!(
                        "invalid path for --ctl-socket ({CLI_USAGE})"
                    ));
                }
                ctl_socket = Some(std::path::PathBuf::from(val));
                i += 2;
            } else if let Some(rest) = arg
                .to_str()
                .and_then(|s| s.strip_prefix("--ctl-socket="))
            {
                if rest.is_empty() {
                    return CliAction::Error(format!(
                        "missing path for --ctl-socket ({CLI_USAGE})"
                    ));
                }
                ctl_socket = Some(std::path::PathBuf::from(rest));
                i += 1;
            } else {
                i += 1;
            }
        }
        return CliAction::LaunchGui { ctl_socket };
    }

    let mut path: Option<std::path::PathBuf> = None;
    let mut device_name: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--pair-from-file" {
            let Some(val) = args.get(i + 1) else {
                return CliAction::Error(format!(
                    "missing path for --pair-from-file ({CLI_USAGE})"
                ));
            };
            if val.is_empty() || val.to_str().is_some_and(|s| s.starts_with('-')) {
                return CliAction::Error(format!(
                    "invalid path for --pair-from-file ({CLI_USAGE})"
                ));
            }
            path = Some(std::path::PathBuf::from(val));
            i += 2;
        } else if let Some(rest) = arg
            .to_str()
            .and_then(|s| s.strip_prefix("--pair-from-file="))
        {
            if rest.is_empty() {
                return CliAction::Error(format!(
                    "missing path for --pair-from-file ({CLI_USAGE})"
                ));
            }
            path = Some(std::path::PathBuf::from(rest));
            i += 1;
        } else if arg == "--name" {
            let Some(val) = args.get(i + 1) else {
                return CliAction::Error(format!("missing value for --name ({CLI_USAGE})"));
            };
            let Some(name_str) = val.to_str() else {
                return CliAction::Error("--name must be valid UTF-8".to_owned());
            };
            if name_str.trim().is_empty() {
                return CliAction::Error("--name must not be empty".to_owned());
            }
            device_name = Some(name_str.to_owned());
            i += 2;
        } else if let Some(rest) = arg.to_str().and_then(|s| s.strip_prefix("--name=")) {
            if rest.trim().is_empty() {
                return CliAction::Error("--name must not be empty".to_owned());
            }
            device_name = Some(rest.to_owned());
            i += 1;
        } else {
            return CliAction::Error(format!("unexpected argument ({CLI_USAGE})"));
        }
    }

    match path {
        Some(path) => CliAction::PairFromFile(PairFromFileCli { path, device_name }),
        None => CliAction::Error(format!("missing path for --pair-from-file ({CLI_USAGE})")),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn run_pair_from_file(cli: PairFromFileCli) -> std::process::ExitCode {
    let Some(profile_dir) = ut_client::profile_store::PairedProfileStore::default_dir() else {
        eprintln!("pair failed: 无法确定本机配置目录（缺少 HOME / APPDATA）");
        return std::process::ExitCode::FAILURE;
    };
    let profile_store = ut_client::profile_store::PairedProfileStore::new(profile_dir);
    let key_store = match ut_client::keystore::DeviceKeyStore::open_native() {
        Ok(ks) => ks,
        Err(err) => {
            eprintln!("pair failed: {err}");
            return std::process::ExitCode::FAILURE;
        }
    };
    match ut_client::hub_link::pair_from_link_file(
        &cli.path,
        cli.device_name,
        &profile_store,
        &key_store,
        CLI_PAIRING_TIMEOUT,
    ) {
        Ok(profile) => {
            let device_id = profile
                .device_id
                .as_ref()
                .map(|id| id.0.as_str())
                .unwrap_or("unknown");
            println!("paired hub {} as device {}", profile.hub_id.0, device_id);
            std::process::ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("pair failed: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn main() -> std::process::ExitCode {
    use std::process::Termination as _;

    match parse_cli_args(std::env::args_os().skip(1)) {
        CliAction::LaunchGui { ctl_socket } => {
            ut_app::ui::ctl::set_ctl_socket_path(ctl_socket);
        }
        CliAction::PairFromFile(cli) => return run_pair_from_file(cli),
        CliAction::Error(err) => {
            eprintln!("pair failed: {err}");
            return std::process::ExitCode::FAILURE;
        }
    }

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
    .report()
}

#[cfg(all(
    test,
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::PathBuf;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn cli_launches_gui_when_pair_flag_absent() {
        assert_eq!(
            parse_cli_args(os(&[])),
            CliAction::LaunchGui { ctl_socket: None }
        );
        assert_eq!(
            parse_cli_args(os(&["-psn_0_12345"])),
            CliAction::LaunchGui { ctl_socket: None }
        );
        assert_eq!(
            parse_cli_args(os(&["--ctl-socket", "/tmp/ut-app.sock"])),
            CliAction::LaunchGui {
                ctl_socket: Some(PathBuf::from("/tmp/ut-app.sock"))
            }
        );
    }

    #[test]
    fn cli_parses_pair_from_file_with_optional_name() {
        assert_eq!(
            parse_cli_args(os(&["--pair-from-file", "/tmp/pair.link"])),
            CliAction::PairFromFile(PairFromFileCli {
                path: PathBuf::from("/tmp/pair.link"),
                device_name: None,
            })
        );
        assert_eq!(
            parse_cli_args(os(&[
                "--pair-from-file=/tmp/pair.link",
                "--name",
                "Work MacBook"
            ])),
            CliAction::PairFromFile(PairFromFileCli {
                path: PathBuf::from("/tmp/pair.link"),
                device_name: Some("Work MacBook".to_owned()),
            })
        );
        assert_eq!(
            parse_cli_args(os(&[
                "--name=Studio Mac",
                "--pair-from-file",
                "/tmp/pair.link"
            ])),
            CliAction::PairFromFile(PairFromFileCli {
                path: PathBuf::from("/tmp/pair.link"),
                device_name: Some("Studio Mac".to_owned()),
            })
        );
    }

    #[test]
    fn cli_rejects_malformed_pair_from_file_args_without_echoing_extra_values() {
        assert!(matches!(
            parse_cli_args(os(&["--pair-from-file"])),
            CliAction::Error(_)
        ));
        assert!(matches!(
            parse_cli_args(os(&["--pair-from-file", "--name", "Mac"])),
            CliAction::Error(_)
        ));
        let err = match parse_cli_args(os(&[
            "--pair-from-file",
            "/tmp/pair.link",
            "untread://pair#secret-never-echo",
        ])) {
            CliAction::Error(e) => e,
            other => panic!("expected error, got {other:?}"),
        };
        assert!(!err.contains("secret-never-echo"), "leaked arg: {err}");
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
compile_error!(
    "Desktop binary runs on macOS, Windows or Linux; Android builds the `ut-app` lib via `nsh package --target android`."
);
