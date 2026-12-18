//! Emit compile-time version metadata for §4.4 `VersionReport` (commit SHA, CI `build_seq`, target).

use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    println!("cargo:rerun-if-env-changed=UT_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=UT_GIT_COMMIT");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rerun-if-env-changed=UT_BUILD_SEQ");
    println!("cargo:rerun-if-env-changed=UT_BUILT_AT");

    let commit = std::env::var("UT_BUILD_COMMIT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("UT_GIT_COMMIT")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            std::env::var("GITHUB_SHA")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            watch_git_head();
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=UT_BUILD_COMMIT={commit}");

    let build_seq = std::env::var("UT_BUILD_SEQ").unwrap_or_default();
    println!("cargo:rustc-env=UT_BUILD_SEQ={build_seq}");

    let built_at = std::env::var("UT_BUILT_AT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis().to_string())
                .unwrap_or_else(|_| "0".to_string())
        });
    println!("cargo:rustc-env=UT_BUILT_AT={built_at}");

    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown".to_string());
    println!("cargo:rustc-env=UT_BUILD_TARGET={target}");
}

fn watch_git_head() {
    let Ok(out) = Command::new("git")
        .args(["rev-parse", "--git-path", "HEAD"])
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let head = std::path::PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    if !head.exists() {
        return;
    }
    println!("cargo:rerun-if-changed={}", head.display());
    if let Ok(contents) = std::fs::read_to_string(&head)
        && let Some(ref_name) = contents.trim().strip_prefix("ref:")
    {
        let ref_name = ref_name.trim();
        for git_arg in [ref_name, "packed-refs"] {
            if !git_arg.is_empty()
                && let Ok(ref_out) = Command::new("git")
                    .args(["rev-parse", "--git-path", git_arg])
                    .output()
                && ref_out.status.success()
            {
                let p = std::path::PathBuf::from(String::from_utf8_lossy(&ref_out.stdout).trim());
                if p.exists() {
                    println!("cargo:rerun-if-changed={}", p.display());
                }
            }
        }
    }
}
