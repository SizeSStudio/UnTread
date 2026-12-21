//! Native Rust KB core. The public modules are intentionally independent of hub and clients.

#![deny(unsafe_code)]

pub mod curation;
pub mod importer;
pub mod ingest;
pub mod model;
pub mod ontology;
pub mod ontology_l3;
pub mod parity;
pub mod policy;
pub mod search;
pub mod store;
pub mod vault;

pub use curation::{
    HumanOverride, OverrideInput, delete_override, list_overrides, set_override,
};
pub use importer::{ImportError, ImportReport, Importer, VaultVerification};
pub use ingest::{
    IngestError, IngestMount, IngestRecord, IngestReport, Ingestor, ingest_mount, ingest_record,
};
pub use model::{
    AccessScope, Artifact, ArtifactVersion, Chunk, Claim, DocFamily, Entity, Event, Freshness,
    Lifecycle, Provenance, Relation, RelationConfidence, Sensitivity, View,
};
pub use ontology::{
    AliasWarning, EdgeView, EntityCard, EntityMergeReport, GraphEdge, GraphNode, GraphPath,
    GraphQuery, GraphView, LegacyBackfillReport, OntologyReport, PersonSummary, RelationInput,
    backfill_legacy_graph_edges, clean_generic_aliases, detect_generic_aliases, entity_card,
    graph_view, materialize_skeleton, merge_entity, merge_entity_detailed, people_directory,
    preview_merge_entity, upsert_relation,
};
pub use ontology_l3::{
    CanonicalEntityHint, L3_PROMPT_VERSION, L3ApplyReport, L3EntityProposal, L3ExtractionPayload,
    L3MergeProposal, L3Pack, L3RelationProposal, OntologyStats, PackArtifact, PackBuildOptions,
    apply_l3_extraction, build_l3_packs, ontology_stats, parse_l3_json, verify_quote_grounding,
};
pub use parity::{ParityCounts, ParityError, ParityReport, compare, compare_with_vault};
pub use search::{
    ClaimRow, ClaimsQuery, Completeness, Outline, Overview, RecentItem, RecentQuery, SearchError,
    SearchHit, SearchResult, TimelineItem, TimelineQuery, TimelineResult, ViewRow,
};
pub use store::{ReadPool, Store, StoreError};
