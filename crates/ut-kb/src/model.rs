//! Stable, serializable KB domain vocabulary.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entity {
    pub id: String,
    pub kind: String,
    pub domain: String,
    pub name: String,
    pub summary: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Artifact {
    pub id: String,
    pub kind: String,
    pub category: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub mount_id: String,
    pub uri: String,
    pub title: String,
    pub summary: String,
    pub mtime: i64,
    pub sensitivity: Sensitivity,
    pub doc_class: String,
    pub doc_class_confidence: f64,
    pub entity_confidence: f64,
    pub classification_source: String,
    pub doc_family_id: String,
    pub version_rank: String,
    pub version_label: String,
    pub lifecycle: Lifecycle,
    pub superseded_by: Option<String>,
    pub blob_key: String,
    pub blob_sha256: String,
    pub vault_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactVersion {
    pub id: i64,
    pub artifact_id: String,
    pub version_no: i64,
    pub blob_key: String,
    pub blob_sha256: String,
    pub mtime: i64,
    pub title: String,
    pub pinned: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Event {
    pub id: i64,
    pub event_key: Option<String>,
    pub kind: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub ts: String,
    pub agent: String,
    pub summary: String,
    pub artifact_id: Option<String>,
    pub sensitivity: Sensitivity,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Claim {
    pub id: i64,
    pub claim_key: Option<String>,
    pub domain: String,
    pub entity_id: Option<String>,
    pub topic: String,
    pub text: String,
    pub status: String,
    pub superseded_by: Option<String>,
    pub source_artifact: Option<String>,
    pub doc_date: String,
    pub confidence: f64,
    pub sensitivity: Sensitivity,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct View {
    pub id: i64,
    pub view_key: Option<String>,
    pub domain: String,
    pub entity_id: Option<String>,
    pub observer: String,
    pub topic: String,
    pub text: String,
    pub source_artifact: Option<String>,
    pub sensitivity: Sensitivity,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Chunk {
    pub id: i64,
    pub artifact_id: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub ordinal: i64,
    pub heading: String,
    pub raw_text: String,
    pub est_tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DocFamily {
    pub id: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub format_group: String,
    pub norm_stem: String,
    pub version_label: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Lifecycle {
    Canonical,
    Draft,
    Superseded,
    Legacy,
}

impl Lifecycle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Canonical => "canonical",
            Self::Draft => "draft",
            Self::Superseded => "superseded",
            Self::Legacy => "legacy",
        }
    }
    pub fn parse(value: &str) -> Self {
        match value {
            "draft" => Self::Draft,
            "superseded" => Self::Superseded,
            "legacy" => Self::Legacy,
            _ => Self::Canonical,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    PublicWork,
    Standard,
    PrivateSelf,
}

impl Sensitivity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PublicWork => "public_work",
            Self::Standard => "standard",
            Self::PrivateSelf => "private_self",
        }
    }
    pub fn parse(value: &str) -> Self {
        match value {
            "public_work" => Self::PublicWork,
            "private_self" => Self::PrivateSelf,
            _ => Self::Standard,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AccessScope {
    Owner,
    NonSensitive,
    WorkOnly,
}

impl AccessScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::NonSensitive => "non_sensitive",
            Self::WorkOnly => "work_only",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Provenance {
    pub source_ref: Option<String>,
    pub event_id: Option<i64>,
    pub artifact_id: Option<String>,
    pub entity_id: Option<String>,
    pub matter_id: Option<String>,
    pub claim_id: Option<i64>,
    pub observed_at: Option<String>,
    pub recorded_at: Option<String>,
    pub provenance_kind: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    // Person <-> Person semantic relations
    ReportsTo,
    Manages,
    CollaboratesWith,
    AlignedWith,
    EscalatesTo,
    Advises,
    ClientContactOf,
    FamilyOf,
    // Project <-> Project semantic relations
    EvolvesFrom,
    SharesResourceWith,
    Constrains,
    FeedsInto,
    Mirrors,
    // Shared / existing ontology relations
    BelongsTo,
    OwnsWorkstream,
    OwnsProject,
    OwnsRepo,
    RoleIn,
    ParticipatesIn,
    CollaboratesOn,
    AuthoredBy,
    InteractsWith,
    ClientOf,
    PartnerOf,
    CompetesWith,
    Delivers,
    Blocks,
    DependsOn,
    ConflictsWith,
    Mitigates,
    Affects,
    RelatesTo,
}

impl RelationKind {
    pub const ALL: &'static [Self] = &[
        Self::ReportsTo,
        Self::Manages,
        Self::CollaboratesWith,
        Self::AlignedWith,
        Self::EscalatesTo,
        Self::Advises,
        Self::ClientContactOf,
        Self::FamilyOf,
        Self::EvolvesFrom,
        Self::SharesResourceWith,
        Self::Constrains,
        Self::FeedsInto,
        Self::Mirrors,
        Self::BelongsTo,
        Self::OwnsWorkstream,
        Self::OwnsProject,
        Self::OwnsRepo,
        Self::RoleIn,
        Self::ParticipatesIn,
        Self::CollaboratesOn,
        Self::AuthoredBy,
        Self::InteractsWith,
        Self::ClientOf,
        Self::PartnerOf,
        Self::CompetesWith,
        Self::Delivers,
        Self::Blocks,
        Self::DependsOn,
        Self::ConflictsWith,
        Self::Mitigates,
        Self::Affects,
        Self::RelatesTo,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReportsTo => "reports_to",
            Self::Manages => "manages",
            Self::CollaboratesWith => "collaborates_with",
            Self::AlignedWith => "aligned_with",
            Self::EscalatesTo => "escalates_to",
            Self::Advises => "advises",
            Self::ClientContactOf => "client_contact_of",
            Self::FamilyOf => "family_of",
            Self::EvolvesFrom => "evolves_from",
            Self::SharesResourceWith => "shares_resource_with",
            Self::Constrains => "constrains",
            Self::FeedsInto => "feeds_into",
            Self::Mirrors => "mirrors",
            Self::BelongsTo => "belongs_to",
            Self::OwnsWorkstream => "owns_workstream",
            Self::OwnsProject => "owns_project",
            Self::OwnsRepo => "owns_repo",
            Self::RoleIn => "role_in",
            Self::ParticipatesIn => "participates_in",
            Self::CollaboratesOn => "collaborates_on",
            Self::AuthoredBy => "authored_by",
            Self::InteractsWith => "interacts_with",
            Self::ClientOf => "client_of",
            Self::PartnerOf => "partner_of",
            Self::CompetesWith => "competes_with",
            Self::Delivers => "delivers",
            Self::Blocks => "blocks",
            Self::DependsOn => "depends_on",
            Self::ConflictsWith => "conflicts_with",
            Self::Mitigates => "mitigates",
            Self::Affects => "affects",
            Self::RelatesTo => "relates_to",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "reports_to" => Some(Self::ReportsTo),
            "manages" => Some(Self::Manages),
            "collaborates_with" => Some(Self::CollaboratesWith),
            "aligned_with" => Some(Self::AlignedWith),
            "escalates_to" => Some(Self::EscalatesTo),
            "advises" => Some(Self::Advises),
            "client_contact_of" => Some(Self::ClientContactOf),
            "family_of" => Some(Self::FamilyOf),
            "evolves_from" => Some(Self::EvolvesFrom),
            "shares_resource_with" => Some(Self::SharesResourceWith),
            "constrains" => Some(Self::Constrains),
            "feeds_into" => Some(Self::FeedsInto),
            "mirrors" => Some(Self::Mirrors),
            "belongs_to" => Some(Self::BelongsTo),
            "owns_workstream" => Some(Self::OwnsWorkstream),
            "owns_project" => Some(Self::OwnsProject),
            "owns_repo" => Some(Self::OwnsRepo),
            "role_in" => Some(Self::RoleIn),
            "participates_in" => Some(Self::ParticipatesIn),
            "collaborates_on" => Some(Self::CollaboratesOn),
            "authored_by" => Some(Self::AuthoredBy),
            "interacts_with" => Some(Self::InteractsWith),
            "client_of" => Some(Self::ClientOf),
            "partner_of" => Some(Self::PartnerOf),
            "competes_with" => Some(Self::CompetesWith),
            "delivers" => Some(Self::Delivers),
            "blocks" => Some(Self::Blocks),
            "depends_on" => Some(Self::DependsOn),
            "conflicts_with" => Some(Self::ConflictsWith),
            "mitigates" => Some(Self::Mitigates),
            "affects" => Some(Self::Affects),
            "relates_to" => Some(Self::RelatesTo),
            _ => None,
        }
    }

    /// Relations that are inherently personal/private and must never be exposed in `work_only`.
    pub const fn is_private(self) -> bool {
        matches!(self, Self::FamilyOf)
    }

    /// Returns whether this relation is permitted in automated work-corpus L3 extraction.
    pub const fn is_l3_work_allowed(self) -> bool {
        !matches!(
            self,
            Self::FamilyOf | Self::AuthoredBy | Self::CollaboratesOn | Self::OwnsRepo
        )
    }
}

impl std::fmt::Display for RelationKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for RelationKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| format!("unknown relation kind `{s}`"))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RelationConfidence {
    Observed,
    Inferred,
    Confirmed,
    Curated,
}

impl RelationConfidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::Inferred => "inferred",
            Self::Confirmed => "confirmed",
            Self::Curated => "curated",
        }
    }

    pub fn parse(value: &str) -> Self {
        Self::parse_strict(value).unwrap_or(Self::Observed)
    }

    pub fn parse_strict(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "inferred" => Some(Self::Inferred),
            "observed" => Some(Self::Observed),
            "confirmed" => Some(Self::Confirmed),
            "curated" => Some(Self::Curated),
            _ => None,
        }
    }

    /// Path confidence is bounded by the weakest hop (`inferred < observed < confirmed < curated`).
    pub const fn weakest(self, other: Self) -> Self {
        match (self, other) {
            (Self::Inferred, _) | (_, Self::Inferred) => Self::Inferred,
            (Self::Observed, _) | (_, Self::Observed) => Self::Observed,
            (Self::Confirmed, _) | (_, Self::Confirmed) => Self::Confirmed,
            (Self::Curated, Self::Curated) => Self::Curated,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Relation {
    pub src: String,
    pub dst: String,
    pub rel: String,
    pub weight: f64,
    pub confidence: RelationConfidence,
    pub evidence_artifact: Option<String>,
    pub evidence_version: Option<String>,
    pub evidence_quote: String,
    pub meta_json: String,
    pub first_seen: String,
    pub last_seen: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Freshness {
    pub last_source_seen_at: Option<String>,
    pub last_ingested_at: Option<String>,
    pub last_successful_sync_at: Option<String>,
    pub last_indexed_at: Option<String>,
    pub stale_reason: Option<String>,
    pub migration_epoch: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relation_kind_parses_and_roundtrips_all_macro_and_legacy_kinds() {
        let required_person = [
            "reports_to",
            "manages",
            "collaborates_with",
            "aligned_with",
            "escalates_to",
            "advises",
            "client_contact_of",
            "family_of",
            "conflicts_with",
            "interacts_with",
            "partner_of",
        ];
        let required_project = [
            "evolves_from",
            "shares_resource_with",
            "constrains",
            "feeds_into",
            "mirrors",
            "belongs_to",
            "depends_on",
            "blocks",
            "affects",
            "conflicts_with",
            "competes_with",
            "mitigates",
            "interacts_with",
        ];
        for raw in required_person.into_iter().chain(required_project) {
            let parsed = RelationKind::parse(raw).unwrap_or_else(|| panic!("missing {raw}"));
            assert_eq!(parsed.as_str(), raw);
            let serialized = serde_json::to_string(&parsed).unwrap();
            let roundtrip: RelationKind = serde_json::from_str(&serialized).unwrap();
            assert_eq!(roundtrip, parsed);
        }
        assert!(RelationKind::parse("not_a_real_rel").is_none());
        assert!(RelationKind::FamilyOf.is_private());
        assert!(!RelationKind::FamilyOf.is_l3_work_allowed());
        assert!(!RelationKind::CollaboratesWith.is_private());
        assert!(RelationKind::CollaboratesWith.is_l3_work_allowed());
        assert!(RelationKind::FeedsInto.is_l3_work_allowed());
    }

    #[test]
    fn relation_confidence_supports_curated_lattice() {
        assert_eq!(
            RelationConfidence::parse_strict("curated"),
            Some(RelationConfidence::Curated)
        );
        assert_eq!(RelationConfidence::parse("curated"), RelationConfidence::Curated);
        assert!(RelationConfidence::parse_strict("bogus").is_none());
        assert_eq!(
            RelationConfidence::Curated.weakest(RelationConfidence::Confirmed),
            RelationConfidence::Confirmed
        );
        assert_eq!(
            RelationConfidence::Curated.weakest(RelationConfidence::Curated),
            RelationConfidence::Curated
        );
        assert_eq!(
            RelationConfidence::Curated.weakest(RelationConfidence::Inferred),
            RelationConfidence::Inferred
        );
    }
}
