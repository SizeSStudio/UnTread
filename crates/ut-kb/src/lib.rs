//! Native Rust KB core. The public modules are intentionally independent of hub and clients.

#![deny(unsafe_code)]

pub mod curation;
pub mod importer;
pub mod ingest;
pub mod model;
pub mod parity;
pub mod policy;
pub mod search;
pub mod store;
pub mod vault;

pub use importer::{ImportError, ImportReport, Importer, VaultVerification};
pub use ingest::{
    IngestError, IngestMount, IngestRecord, IngestReport, Ingestor, ingest_mount, ingest_record,
};
pub use model::{
    AccessScope, Artifact, ArtifactVersion, Chunk, Claim, DocFamily, Entity, Event, Freshness,
    Lifecycle, Provenance, Sensitivity, View,
};
pub use parity::{ParityCounts, ParityError, ParityReport, compare, compare_with_vault};
pub use search::{ClaimRow, Completeness, Outline, Overview, SearchError, SearchHit, SearchResult};
pub use store::{ReadPool, Store, StoreError};
