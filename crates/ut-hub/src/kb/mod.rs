//! Read-only bridge to the frozen TypeScript knowledge base and the cutover capture queue.
//!
//! The legacy database is opened with SQLite's OS-level read-only flag on every query. The bridge
//! never runs migrations, recovery, or a write transaction against the legacy file.

mod bridge;
#[cfg(test)]
mod bridge_tests;
mod capture;
pub mod kb_view;
pub mod macro_relations;
pub mod mcp_stdio;
pub mod ontology_l3;
pub mod ontology_view;
pub mod person_profiles;
pub mod relink;
mod router;
pub mod sync;
pub mod timeline;

pub use bridge::{
    BridgeFreshness, BridgeStatus, KbCounts, KbScope, LegacyKbBridge, Provenance, evaluate_kb_scope,
};
pub use capture::{CaptureEntry, CaptureQueue, CaptureStats};
pub use router::{KbRouter, NativeKbBridge, capture_pending, read_capture_stats, router_from_home};
pub use sync::{
    CaptureDrainReport, EventsSyncReport, IngestState, ProjectDirIngest, ProjectsIngestSummary,
    SyncError, count_pending_capture, derive_mount_id, drain_capture_into_kb, format_parity_text,
    ingest_configured_projects, ingest_directory, load_state, save_state, state_path,
    sync_ontology_skeleton_if_needed, sync_project_events_into_kb,
};
