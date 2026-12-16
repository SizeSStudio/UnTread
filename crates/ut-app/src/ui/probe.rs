//! Optional release probe instrumentation (gated by `UT_PROBE_METRICS` / `UT_PROBE_AUTO_QUIT_MS`).
//!
//! Never runs during normal launches or headless tests unless explicitly requested via env vars.

use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use nsh_core::{element::desktop::quit, prelude::*};

static PROCESS_START: OnceLock<Instant> = OnceLock::new();
static FIRST_LAYOUT_LOGGED: AtomicBool = AtomicBool::new(false);

/// Records the process entry timestamp in `main()`.
pub fn mark_process_start() {
    let _ = PROCESS_START.set(Instant::now());
}

fn elapsed_ms() -> f64 {
    PROCESS_START
        .get()
        .map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0)
}

/// Emits startup milestones and optionally schedules auto-quit when probe env vars are set.
pub fn attach_probe_hooks() {
    let enabled = std::env::var_os("UT_PROBE_METRICS").is_some();
    if enabled {
        eprintln!("UT_PROBE root_built_ms={:.2}", elapsed_ms());
    }

    if let Some(ms) = std::env::var("UT_PROBE_AUTO_QUIT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        set_timeout(Duration::from_millis(ms), move || {
            if enabled {
                eprintln!("UT_PROBE auto_quit_ms={:.2}", elapsed_ms());
            }
            quit();
        });
    }
}

/// Logs the first root layout callback timing once when `UT_PROBE_METRICS` is set.
pub fn note_first_layout() {
    if std::env::var_os("UT_PROBE_METRICS").is_some()
        && !FIRST_LAYOUT_LOGGED.swap(true, Ordering::Relaxed)
    {
        eprintln!("UT_PROBE first_layout_ms={:.2}", elapsed_ms());
    }
}

/// Returns true only when `UT_PROBE_AUTO_STREAM` is explicitly set to exercise live streaming.
pub fn should_auto_stream() -> bool {
    std::env::var_os("UT_PROBE_AUTO_STREAM").is_some()
}
