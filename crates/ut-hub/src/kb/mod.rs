//! Read-only bridge to the frozen TypeScript knowledge base and the cutover capture queue.
//!
//! The legacy database is opened with SQLite's OS-level read-only flag on every query. The bridge
//! never runs migrations, recovery, or a write transaction against the legacy file.

mod bridge;
#[cfg(test)]
mod bridge_tests;
mod capture;
mod router;

pub use bridge::{
    BridgeFreshness, BridgeStatus, KbCounts, KbScope, LegacyKbBridge, Provenance, evaluate_kb_scope,
};
pub use capture::{CaptureEntry, CaptureQueue, CaptureStats};
pub use router::{KbRouter, NativeKbBridge, capture_pending, read_capture_stats, router_from_home};
