//! Native Rust KB core. The public modules are intentionally independent of hub and clients.

#![deny(unsafe_code)]

pub mod curation;
pub mod decisions;
pub mod importer;
pub mod ingest;
pub mod model;
pub mod ontology;
pub mod ontology_l3;
pub mod parity;
pub mod pending;
pub mod policy;
pub mod runtime_config;
pub mod search;
pub mod staffing;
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
    Lifecycle, Provenance, Relation, RelationConfidence, RelationKind, Sensitivity, View,
};
pub use ontology::{
    AliasWarning, EdgeView, EntityCard, EntityMergeReport, GraphEdge, GraphNode, GraphPath,
    GraphQuery, GraphView, LegacyBackfillReport, MacroApplyReport, MacroEntityMerge,
    MacroPersonProfile, MacroRelationEntry, MacroRelationsConfig, OntologyReport, PersonSummary,
    RelationInput, RelationKindFilter, RelationListFilter, RelationListItem, RelationSetInput,
    apply_macro_relations, backfill_legacy_graph_edges, clean_generic_aliases, delete_relation,
    detect_generic_aliases, entity_card, graph_view, list_relations, materialize_skeleton,
    merge_entity, merge_entity_detailed, people_directory, people_directory_filtered_with_policy,
    preview_merge_entity, set_relation, upsert_relation,
};
pub use staffing::{
    MergeCandidate, PeopleDirectoryFilter, PersonProjectRole, PersonProjectSlot,
    PersonStaffingSummary, PersonWorkProfile, ProjectStaffingAlert, ProjectStaffingContext,
    ProjectStaffingMember, RosterSyncReport, StaffingBookingInput, StaffingImportReport,
    StaffingPersonInput, StaffingPostInput, StaffingProjectInput, StaffingProjectMapConfig,
    StaffingRunMeta, StaffingSnapshotPayload, StaffingStatusReport, WeekLoadSummary,
    WorkRosterEntry, WorkRosterFile, apply_staffing_snapshot, apply_work_roster,
    is_placeholder_person_summary, list_project_staffing_contexts, load_project_staffing_context,
    staffing_status, validate_staffing_snapshot,
};
pub use ontology_l3::{
    CanonicalEntityHint, L3_PROMPT_VERSION, L3ApplyReport, L3EntityProposal, L3ExtractionPayload,
    L3MergeProposal, L3Pack, L3RelationProposal, OntologyStats, PackArtifact, PackBuildOptions,
    apply_l3_extraction, build_l3_packs, ontology_stats, parse_l3_json, verify_quote_grounding,
};
pub use decisions::{
    CalibrationInput, CalibrationRecord, ContextGap, ContextPackCompleteness, ContextPackQuery,
    ContextPackResult, DeadLetterEntry, DecisionConflictWarning, DecisionError, DecisionInput,
    DecisionRecord, DecisionWithCalibration, DecisionsPaths, DropDecisionsReport,
    ImportEventsReport, ImportRevisitsReport, LedgerEntry, PruneDecisionsReport, RecallQuery,
    RecordOutcome, RejectedProposal, SyncReport, SyncState, append_inbox_proposal,
    apply_calibration, build_context_pack, contains_high_risk_secret, decision_content_sha256,
    decisions_schema_user_version, drop_decisions, due_decisions, ensure_decisions_dir,
    has_pending_draining_files, import_decision_events, import_revisits_jsonl,
    init_decisions_schema, list_decision_conflicts, prune_non_decision_entries,
    rebuild_from_ledger, recall_decisions, record_decision_direct, sync_decisions,
};
pub use parity::{ParityCounts, ParityError, ParityReport, compare, compare_with_vault};
pub use pending::{
    PendingError, PendingRepliesQuery, PendingRepliesResult, PendingReplyItem,
    pending_replies_with_policy,
};
pub use policy::{PolicyError, ScopeFilter, ScopePolicy, ScopeTable, WorkOnlyRules};
pub use runtime_config::{
    CalibrationConfig, CalibrationMode, ConflictDetectionConfig, ContextPackConfig, DecisionTrust,
    DecisionsConfig, RuntimeConfigError, SectionWeights, UtRuntimeConfig,
};
pub use search::{
    ClaimRow, ClaimsQuery, Completeness, ContextSearchOptions, ContextSearchStats, Outline,
    Overview, RecentItem, RecentQuery, SearchError, SearchHit, SearchResult, TimelineItem,
    TimelineQuery, TimelineResult, ViewRow,
};
pub use store::{ReadPool, Store, StoreError};
