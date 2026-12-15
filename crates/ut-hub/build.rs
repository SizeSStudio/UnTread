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
