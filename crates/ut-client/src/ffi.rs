//! Isolated minimal FFI wrappers required by desktop OS APIs (12 §7: no `unsafe` outside `ffi`).

#![allow(unsafe_code)]

/// Opens a validated URL or local `.html`/`.htm` path on Windows via `ShellExecuteW` without
/// invoking `cmd.exe` or any shell command interpreter (D3).
#[cfg(target_os = "windows")]
pub(crate) fn shell_execute_open(target: &str) -> Result<(), String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    const SW_SHOWNORMAL: i32 = 1;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }

    let op: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let file: Vec<u16> = std::ffi::OsStr::new(target)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `op` and `file` are NUL-terminated UTF-16 buffers valid for the entire synchronous
    // Win32 `ShellExecuteW` call; all unused pointers are null as permitted by the Win32 API.
    let rc = unsafe {
        ShellExecuteW(
            null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if rc > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed with code {rc}"))
    }
}
