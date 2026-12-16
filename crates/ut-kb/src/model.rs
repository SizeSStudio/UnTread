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
pub enum RelationConfidence {
    Observed,
    Inferred,
    Confirmed,
}

impl RelationConfidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::Inferred => "inferred",
            Self::Confirmed => "confirmed",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "inferred" => Self::Inferred,
            "confirmed" => Self::Confirmed,
            _ => Self::Observed,
        }
    }

    /// Path confidence is bounded by the weakest hop (`inferred < observed < confirmed`).
    pub const fn weakest(self, other: Self) -> Self {
        match (self, other) {
            (Self::Inferred, _) | (_, Self::Inferred) => Self::Inferred,
            (Self::Observed, _) | (_, Self::Observed) => Self::Observed,
            (Self::Confirmed, Self::Confirmed) => Self::Confirmed,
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
