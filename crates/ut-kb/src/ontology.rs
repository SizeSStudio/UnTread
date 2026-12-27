//! Deterministic KB ontology skeleton builder and scoped graph queries.
//!
//! Design boundary:
//! - Deterministic signals (mail headers, corporate email domains, group active speakers,
//!   authored/owned artifacts) materialize `observed` edges with zero LLM cost.
//! - Heuristic structural edges (e.g. `<org>-<workstream>` prefix matching) are marked `inferred`.
//! - Human decisions in `human_overrides` (`rel:<src>|<rel>|<dst>` with `verdict='confirm'|'noise'`)
//!   always outrank automatic edges.
//! - Private sources (`private_self`, `study:personal`, `personal:*`, `self`, `feishu_dm`) never
//!   enter work ontology relations or leak across `AccessScope`.

use crate::curation::{current_utc_rfc3339, entity_noise_sql, entity_summary_sql, noise_sql};
use crate::model::{AccessScope, Entity, RelationConfidence, RelationKind};
use crate::policy::{ScopePolicy, ScopeTable, is_private_domain as policy_is_private_domain};
use crate::search::{
    artifact_filter_with_policy, claims_with_policy, event_filter_with_policy, version_sql,
};
use crate::store::{ReadPool, Store, StoreError};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

const MAX_PARTICIPANTS_PER_ITEM: usize = 12;

/// Technical terms that frequently cause cross-project pollution when attached as
/// organization or customer project aliases.
const GENERIC_ALIAS_TERMS: &[&str] = &[
    "fms",
    "ecs",
    "tos",
    "wms",
    "mes",
    "erp",
    "scheduler",
    "scheduling",
    "component register",
    "api",
    "sdk",
    "llm",
    "agent",
    "platform",
    "system",
    "server",
    "backend",
    "frontend",
    "database",
    "infra",
    "devops",
    "security",
    "compliance",
];

const PUBLIC_EMAIL_DOMAINS: &[&str] = &[
    "gmail.com",
    "googlemail.com",
    "qq.com",
    "foxmail.com",
    "163.com",
    "126.com",
    "sina.com",
    "sohu.com",
    "outlook.com",
    "hotmail.com",
    "live.com",
    "icloud.com",
    "me.com",
    "yahoo.com",
    "proton.me",
    "protonmail.com",
    "example.com",
];

const NON_PERSON_TOKENS: &[&str] = &[
    "bot",
    "robot",
    "noreply",
    "no-reply",
    "daemon",
    "mailrecall",
    "mailer-daemon",
    "system",
    "admin",
    "notifications",
    "notification",
    "support",
    "service",
    "secretariat",
    "newsletter",
    "digest",
    "github",
    "gitlab",
    "jira",
    "feishu",
    "lark",
    "qclaw",
    "claw",
    "none",
    "（无）",
    "(无)",
    "所有人",
    "全体成员",
    "机器人",
    "系统通知",
    "项目日报",
    "项目组",
    "委员会",
    "管理团队",
];

const NON_PERSON_SUFFIXES: &[&str] = &["部", "组", "项目", "团队", "中心", "群", "通知"];

/// Relations treated as pure document-housekeeping noise in default ontology graph views
/// unless explicitly requested in `rel_filter`.
const DEFAULT_HIDDEN_DOC_RELS: &[&str] = &[
    "links_to",
    "same_family",
    "duplicate_of",
    "superseded_by",
    "same_source_export",
    "has_artifact",
    "contains",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RelationInput {
    pub src: String,
    pub dst: String,
    pub rel: String,
    pub weight: f64,
    pub confidence: RelationConfidence,
    pub evidence_artifact: Option<String>,
    pub evidence_quote: String,
    pub meta_json: String,
    pub observed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AliasWarning {
    pub entity_id: String,
    pub entity_name: String,
    pub entity_kind: String,
    pub generic_alias: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct OntologyReport {
    pub scanned_artifacts: u64,
    pub entities_created: u64,
    pub belongs_to_edges: u64,
    pub participates_in_edges: u64,
    pub interacts_with_edges: u64,
    pub workstream_edges: u64,
    #[serde(default)]
    pub stub_summaries_enriched: u64,
    pub relation_counts: BTreeMap<String, u64>,
    pub entity_counts: BTreeMap<String, u64>,
    pub alias_warnings: Vec<AliasWarning>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EdgeView {
    pub direction: String,
    pub src: String,
    pub dst: String,
    pub peer_id: String,
    pub peer_name: String,
    pub peer_kind: String,
    pub peer_domain: String,
    pub rel: String,
    pub weight: f64,
    pub confidence: String,
    pub evidence_artifact: Option<String>,
    pub evidence_quote: String,
    pub last_seen: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EntityCard {
    pub entity: Entity,
    pub outgoing: Vec<EdgeView>,
    pub incoming: Vec<EdgeView>,
    pub docs: Vec<serde_json::Value>,
    pub claims: Vec<serde_json::Value>,
    pub events: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_profile: Option<crate::staffing::PersonWorkProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staffing: Option<crate::staffing::PersonStaffingSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_staffing: Option<crate::staffing::ProjectStaffingContext>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GraphNode {
    pub id: String,
    pub kind: String,
    pub domain: String,
    pub name: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GraphEdge {
    pub src: String,
    pub dst: String,
    pub rel: String,
    pub weight: f64,
    pub confidence: String,
    pub evidence_artifact: Option<String>,
    pub evidence_quote: String,
    pub last_seen: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GraphPath {
    pub hops: usize,
    pub confidence: String,
    pub nodes: Vec<String>,
    pub edges: Vec<GraphEdge>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GraphView {
    pub center: Option<GraphNode>,
    pub target: Option<GraphNode>,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub paths: Vec<GraphPath>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PersonSummary {
    pub id: String,
    pub name: String,
    pub domain: String,
    pub summary: String,
    pub aliases: Vec<String>,
    pub orgs: Vec<String>,
    pub projects: Vec<String>,
    pub top_peers: Vec<String>,
    pub doc_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_profile: Option<crate::staffing::PersonWorkProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staffing: Option<crate::staffing::PersonStaffingSummary>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LegacyBackfillReport {
    pub scanned_edges: u64,
    pub imported_edges: u64,
    pub skipped_missing_entity: u64,
    pub skipped_private: u64,
    pub by_rel: BTreeMap<String, u64>,
}

/// Detailed audit report for a controlled entity merge (`alias_id -> canonical_id`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EntityMergeReport {
    pub merged: bool,
    pub dry_run: bool,
    pub alias_id: String,
    pub canonical_id: String,
    pub aliases_added: Vec<String>,
    pub artifacts_updated: u64,
    pub chunks_updated: u64,
    pub events_updated: u64,
    pub claims_updated: u64,
    pub views_updated: u64,
    pub relations_rewritten: u64,
    pub self_loops_dropped: u64,
    pub overrides_updated: u64,
}

/// Controlled relation write input (`ut kb relation set`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RelationSetInput {
    pub src: String,
    pub rel: String,
    pub dst: String,
    pub weight: f64,
    pub confidence: RelationConfidence,
    pub evidence_artifact: Option<String>,
    pub evidence_quote: String,
    pub visibility: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum RelationKindFilter {
    #[default]
    All,
    PersonPerson,
    ProjectProject,
}

impl RelationKindFilter {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" | "" => Some(Self::All),
            "person-person" | "person_person" | "people" => Some(Self::PersonPerson),
            "project-project" | "project_project" | "projects" => Some(Self::ProjectProject),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RelationListFilter {
    pub src: Option<String>,
    pub dst: Option<String>,
    pub rel: Option<String>,
    pub kind: RelationKindFilter,
    pub confidence: Option<RelationConfidence>,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RelationListItem {
    pub src: String,
    pub src_name: String,
    pub src_kind: String,
    pub src_domain: String,
    pub dst: String,
    pub dst_name: String,
    pub dst_kind: String,
    pub dst_domain: String,
    pub rel: String,
    pub weight: f64,
    pub confidence: String,
    pub visibility: String,
    pub note: String,
    pub evidence_artifact: Option<String>,
    pub evidence_quote: String,
    pub meta_json: String,
    pub first_seen: String,
    pub last_seen: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MacroEntityMerge {
    pub alias_id: String,
    pub canonical_id: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub evidence_artifact: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MacroPersonProfile {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub org: String,
    #[serde(default)]
    pub circle: String,
    #[serde(default)]
    pub stance: String,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MacroRelationEntry {
    pub src: String,
    pub rel: String,
    pub dst: String,
    #[serde(default = "default_macro_weight")]
    pub weight: f64,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub evidence_artifact: Option<String>,
    #[serde(default)]
    pub evidence_quote: String,
}

fn default_macro_weight() -> f64 {
    1.0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MacroRelationsConfig {
    #[serde(default = "default_macro_version")]
    pub version: u32,
    #[serde(default)]
    pub entity_merges: Vec<MacroEntityMerge>,
    #[serde(default)]
    pub people_profiles: Vec<MacroPersonProfile>,
    #[serde(default)]
    pub relations: Vec<MacroRelationEntry>,
}

fn default_macro_version() -> u32 {
    1
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MacroApplyReport {
    pub config_path: String,
    pub config_found: bool,
    pub merges_applied: u64,
    pub merges_skipped: u64,
    pub profiles_created: u64,
    pub profiles_updated: u64,
    pub relations_upserted: u64,
    pub relations_skipped: u64,
    pub warnings: Vec<String>,
}

/// Inserts or updates a single ontology edge while preserving earliest `first_seen`,
/// protecting existing `curated` edges from L2/L3 downgrades or metadata clobbering,
/// and promoting `weight` / `confidence` monotonically.
pub fn upsert_relation(store: &Store, input: &RelationInput) -> Result<(), StoreError> {
    store.transaction(|tx| upsert_relation_tx(tx, input))
}

pub(crate) fn upsert_relation_tx(
    tx: &rusqlite::Transaction<'_>,
    input: &RelationInput,
) -> Result<(), StoreError> {
    if input.src.trim().is_empty() || input.dst.trim().is_empty() || input.src == input.dst {
        return Ok(());
    }
    let quote: String = input.evidence_quote.trim().chars().take(240).collect();
    let meta = if input.meta_json.trim().is_empty() {
        "{}"
    } else {
        input.meta_json.trim()
    };
    let version = match input.evidence_artifact.as_deref() {
        Some(aid) if !aid.trim().is_empty() => tx
            .query_row(
                &format!("SELECT {} FROM artifacts a WHERE a.id=?", version_sql("a")),
                [aid],
                |r| r.get::<_, String>(0),
            )
            .optional()?,
        _ => None,
    };
    tx.execute(
        "INSERT INTO relations(src,dst,rel,weight,confidence,evidence_artifact,evidence_version,evidence_quote,meta_json,first_seen,last_seen)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)
         ON CONFLICT(src,dst,rel) DO UPDATE SET
           weight = CASE
             WHEN excluded.confidence='curated' THEN excluded.weight
             WHEN relations.confidence='curated' THEN relations.weight
             ELSE MAX(relations.weight, excluded.weight)
           END,
           confidence = CASE
             WHEN relations.confidence='curated' OR excluded.confidence='curated' THEN 'curated'
             WHEN relations.confidence='confirmed' OR excluded.confidence='confirmed' THEN 'confirmed'
             WHEN relations.confidence='observed' OR excluded.confidence='observed' THEN 'observed'
             ELSE 'inferred'
           END,
           evidence_artifact = CASE
             WHEN excluded.confidence='curated' AND COALESCE(excluded.evidence_artifact,'')<>'' THEN excluded.evidence_artifact
             WHEN relations.confidence='curated' AND COALESCE(relations.evidence_artifact,'')<>'' THEN relations.evidence_artifact
             ELSE COALESCE(NULLIF(excluded.evidence_artifact,''), relations.evidence_artifact)
           END,
           evidence_version = CASE
             WHEN excluded.confidence='curated' AND COALESCE(excluded.evidence_version,'')<>'' THEN excluded.evidence_version
             WHEN relations.confidence='curated' AND COALESCE(relations.evidence_version,'')<>'' THEN relations.evidence_version
             ELSE COALESCE(NULLIF(excluded.evidence_version,''), relations.evidence_version)
           END,
           evidence_quote = CASE
             WHEN excluded.confidence='curated' AND excluded.evidence_quote<>'' THEN excluded.evidence_quote
             WHEN relations.confidence='curated' AND relations.evidence_quote<>'' THEN relations.evidence_quote
             WHEN excluded.evidence_quote<>'' THEN excluded.evidence_quote
             ELSE relations.evidence_quote
           END,
           meta_json = CASE
             WHEN excluded.confidence='curated' THEN excluded.meta_json
             WHEN relations.confidence='curated' THEN relations.meta_json
             WHEN excluded.meta_json<>'{}' THEN excluded.meta_json
             ELSE relations.meta_json
           END,
           first_seen = CASE WHEN relations.first_seen='' THEN excluded.first_seen ELSE relations.first_seen END,
           last_seen = CASE WHEN excluded.last_seen>relations.last_seen THEN excluded.last_seen ELSE relations.last_seen END",
        params![
            input.src,
            input.dst,
            input.rel,
            input.weight,
            input.confidence.as_str(),
            input.evidence_artifact,
            version,
            quote,
            meta,
            input.observed_at
        ],
    )?;
    Ok(())
}

fn normalize_visibility(
    raw: Option<&str>,
    rel_kind: RelationKind,
    src_domain: &str,
    dst_domain: &str,
) -> Result<String, StoreError> {
    let inherent_private = rel_kind.is_private()
        || policy_is_private_domain(src_domain)
        || policy_is_private_domain(dst_domain);
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(if inherent_private {
            "private_self".into()
        } else {
            "standard".into()
        }),
        Some(v) if v.eq_ignore_ascii_case("private_self") => Ok("private_self".into()),
        Some(v) if v.eq_ignore_ascii_case("standard") => {
            if rel_kind.is_private() {
                Err(StoreError::Invalid(format!(
                    "relation `{}` is inherently private and cannot use visibility `standard`",
                    rel_kind.as_str()
                )))
            } else if policy_is_private_domain(src_domain) || policy_is_private_domain(dst_domain) {
                Err(StoreError::Invalid(
                    "relations involving private/personal domain entities cannot use visibility `standard`"
                        .into(),
                ))
            } else {
                Ok("standard".into())
            }
        }
        Some(other) => Err(StoreError::Invalid(format!(
            "invalid visibility `{other}` (expected `standard` or `private_self`)"
        ))),
    }
}

fn extract_meta_visibility_and_note(rel: &str, meta_json: &str) -> (String, String) {
    let parsed = serde_json::from_str::<serde_json::Value>(meta_json).ok();
    let vis = parsed
        .as_ref()
        .and_then(|v| v.get("visibility"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| {
            if rel.eq_ignore_ascii_case("family_of") {
                "private_self".into()
            } else {
                "standard".into()
            }
        });
    let note = parsed
        .as_ref()
        .and_then(|v| v.get("note"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    (vis, note)
}

/// Validates endpoints and `RelationKind`, then upserts a relation row with structured `meta_json`.
pub fn set_relation(
    store: &Store,
    input: &RelationSetInput,
) -> Result<RelationListItem, StoreError> {
    let src_raw = input.src.trim();
    let dst_raw = input.dst.trim();
    if src_raw.is_empty() || dst_raw.is_empty() {
        return Err(StoreError::Invalid(
            "both --src and --dst entity IDs are required".into(),
        ));
    }
    let rel_kind = RelationKind::parse(&input.rel).ok_or_else(|| {
        StoreError::Invalid(format!(
            "invalid relation kind `{}` (expected a known RelationKind)",
            input.rel
        ))
    })?;
    if !input.weight.is_finite() || input.weight <= 0.0 {
        return Err(StoreError::Invalid(format!(
            "relation weight must be a positive finite number (got {})",
            input.weight
        )));
    }
    let evidence_artifact = input
        .evidence_artifact
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let now = current_utc_rfc3339();

    store.transaction(|tx| {
        let merges = load_entity_merges_map(tx)?;
        let src = follow_merge_map(&merges, src_raw).to_owned();
        let dst = follow_merge_map(&merges, dst_raw).to_owned();
        if src == dst {
            return Err(StoreError::Invalid(format!(
                "self-loop relation is not allowed (`{src}` -> `{dst}`)"
            )));
        }
        let (src_name, src_kind, src_domain): (String, String, String) = tx
            .query_row(
                "SELECT name, kind, domain FROM entities WHERE id=?1",
                [&src],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::Invalid(format!("source entity not found: `{src}`")))?;
        let (dst_name, dst_kind, dst_domain): (String, String, String) = tx
            .query_row(
                "SELECT name, kind, domain FROM entities WHERE id=?1",
                [&dst],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::Invalid(format!("target entity not found: `{dst}`")))?;

        if let Some(ref aid) = evidence_artifact {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM artifacts WHERE id=?1)",
                [aid],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(StoreError::Invalid(format!(
                    "evidence artifact not found: `{aid}`"
                )));
            }
        }

        let visibility = normalize_visibility(
            input.visibility.as_deref(),
            rel_kind,
            &src_domain,
            &dst_domain,
        )?;
        let is_curated = input.confidence == RelationConfidence::Curated;
        let note = input.note.trim().to_owned();
        let mut meta_obj = serde_json::Map::new();
        meta_obj.insert("curated".into(), serde_json::Value::Bool(is_curated));
        meta_obj.insert(
            "visibility".into(),
            serde_json::Value::String(visibility.clone()),
        );
        meta_obj.insert("note".into(), serde_json::Value::String(note.clone()));
        if visibility == "private_self" {
            meta_obj.insert("private".into(), serde_json::Value::Bool(true));
        }
        let meta_json = serde_json::Value::Object(meta_obj).to_string();

        upsert_relation_tx(
            tx,
            &RelationInput {
                src: src.clone(),
                dst: dst.clone(),
                rel: rel_kind.as_str().into(),
                weight: input.weight,
                confidence: input.confidence,
                evidence_artifact: evidence_artifact.clone(),
                evidence_quote: input.evidence_quote.clone(),
                meta_json,
                observed_at: now.clone(),
            },
        )?;

        let (w, conf, ev_art, ev_quote, stored_meta, first_seen, last_seen): (
            f64,
            String,
            Option<String>,
            String,
            String,
            String,
            String,
        ) = tx.query_row(
            "SELECT weight, confidence, evidence_artifact, evidence_quote, meta_json, first_seen, last_seen
             FROM relations WHERE src=?1 AND dst=?2 AND rel=?3",
            params![src, dst, rel_kind.as_str()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )?;
        let (stored_vis, stored_note) =
            extract_meta_visibility_and_note(rel_kind.as_str(), &stored_meta);
        Ok(RelationListItem {
            src,
            src_name,
            src_kind,
            src_domain,
            dst,
            dst_name,
            dst_kind,
            dst_domain,
            rel: rel_kind.as_str().into(),
            weight: w,
            confidence: conf,
            visibility: stored_vis,
            note: stored_note,
            evidence_artifact: ev_art,
            evidence_quote: ev_quote,
            meta_json: stored_meta,
            first_seen,
            last_seen,
        })
    })
}

/// Lists entity-to-entity relations matching optional filters (`ut kb relation list`).
pub fn list_relations(
    pool: &ReadPool,
    filter: &RelationListFilter,
) -> Result<Vec<RelationListItem>, StoreError> {
    let conn = pool.connection()?;
    let cap = if filter.limit == 0 {
        200
    } else {
        filter.limit.clamp(1, 2000)
    } as i64;
    let src_f = filter
        .src
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let dst_f = filter
        .dst
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let rel_f = filter
        .rel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let conf_f = filter.confidence.map(|c| c.as_str().to_owned());
    let kind_clause = match filter.kind {
        RelationKindFilter::All => "1=1",
        RelationKindFilter::PersonPerson => "es.kind = 'person' AND ed.kind = 'person'",
        RelationKindFilter::ProjectProject => {
            "es.kind IN ('project','program','workstream') AND ed.kind IN ('project','program','workstream')"
        }
    };
    let sql = format!(
        "SELECT r.src, es.name, es.kind, es.domain,
                r.dst, ed.name, ed.kind, ed.domain,
                r.rel, r.weight, r.confidence, r.evidence_artifact,
                r.evidence_quote, r.meta_json, r.first_seen, r.last_seen
         FROM relations r
         JOIN entities es ON es.id = r.src
         JOIN entities ed ON ed.id = r.dst
         WHERE {kind_clause}
           AND (?1 IS NULL OR r.src = ?1)
           AND (?2 IS NULL OR r.dst = ?2)
           AND (?3 IS NULL OR lower(r.rel) = ?3)
           AND (?4 IS NULL OR lower(r.confidence) = ?4)
         ORDER BY CASE lower(r.confidence)
                    WHEN 'curated' THEN 0
                    WHEN 'confirmed' THEN 1
                    WHEN 'observed' THEN 2
                    ELSE 3
                  END, r.weight DESC, r.last_seen DESC, r.src ASC, r.dst ASC
         LIMIT ?5"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params![src_f, dst_f, rel_f, conf_f, cap], |r| {
            let rel: String = r.get(8)?;
            let meta_json: String = r.get(13)?;
            let (visibility, note) = extract_meta_visibility_and_note(&rel, &meta_json);
            Ok(RelationListItem {
                src: r.get(0)?,
                src_name: r.get(1)?,
                src_kind: r.get(2)?,
                src_domain: r.get(3)?,
                dst: r.get(4)?,
                dst_name: r.get(5)?,
                dst_kind: r.get(6)?,
                dst_domain: r.get(7)?,
                rel,
                weight: r.get(9)?,
                confidence: r.get(10)?,
                visibility,
                note,
                evidence_artifact: r.get(11)?,
                evidence_quote: r.get(12)?,
                meta_json,
                first_seen: r.get(14)?,
                last_seen: r.get(15)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Deletes a single relation identified by `(src, rel, dst)` (`ut kb relation delete`).
pub fn delete_relation(
    store: &Store,
    src: &str,
    rel: &str,
    dst: &str,
) -> Result<bool, StoreError> {
    let src = src.trim();
    let dst = dst.trim();
    let rel = rel.trim().to_ascii_lowercase();
    if src.is_empty() || dst.is_empty() || rel.is_empty() {
        return Err(StoreError::Invalid(
            "--src, --rel, and --dst are all required".into(),
        ));
    }
    store.transaction(|tx| {
        let deleted = tx.execute(
            "DELETE FROM relations WHERE src=?1 AND lower(rel)=?2 AND dst=?3",
            params![src, rel, dst],
        )?;
        Ok(deleted > 0)
    })
}

/// Applies an external `macro-relations.yaml` overlay idempotently:
/// 1. `entity_merges` (reusing safe entity merge logic)
/// 2. `people_profiles` (updates `name` / `summary` / `aliases_json` and marks curated so L2 `--build` cannot overwrite)
/// 3. `relations` (upserts `confidence = 'curated'` macro relations with visibility/note/evidence)
pub fn apply_macro_relations(
    store: &Store,
    cfg: &MacroRelationsConfig,
    config_path: &str,
) -> Result<MacroApplyReport, StoreError> {
    let now = current_utc_rfc3339();
    store.transaction(|tx| {
        let mut report = MacroApplyReport {
            config_path: config_path.to_owned(),
            config_found: true,
            ..Default::default()
        };

        // 1. Idempotent entity merges.
        for merge in &cfg.entity_merges {
            let alias_id = merge.alias_id.trim();
            let canonical_id = merge.canonical_id.trim();
            if alias_id.is_empty() || canonical_id.is_empty() || alias_id == canonical_id {
                report.merges_skipped += 1;
                continue;
            }
            let reason = if merge.reason.trim().is_empty() {
                "macro-relations.yaml merge"
            } else {
                merge.reason.trim()
            };
            let res = merge_entity_tx_detailed(
                tx,
                alias_id,
                canonical_id,
                reason,
                RelationConfidence::Curated,
                merge.evidence_artifact.as_deref(),
                &now,
            )?;
            if res.merged {
                report.merges_applied += 1;
            } else {
                report.merges_skipped += 1;
            }
        }

        // 2. Curated people profiles.
        let merges = load_entity_merges_map(tx)?;
        for profile in &cfg.people_profiles {
            let raw_id = profile.id.trim();
            if raw_id.is_empty() {
                report
                    .warnings
                    .push("skipped people_profiles entry with empty id".into());
                continue;
            }
            let id = follow_merge_map(&merges, raw_id).to_owned();
            let is_private_profile = profile.private
                || profile
                    .visibility
                    .as_deref()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("private_self"))
                || profile.circle.trim().eq_ignore_ascii_case("life")
                || profile
                    .domain
                    .as_deref()
                    .is_some_and(policy_is_private_domain);

            let existing: Option<(String, String, String, String)> = tx
                .query_row(
                    "SELECT domain, name, summary, aliases_json FROM entities WHERE id=?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;

            let summary_text = if !profile.summary.trim().is_empty() {
                profile.summary.trim().to_owned()
            } else if !profile.role.trim().is_empty() && !profile.org.trim().is_empty() {
                format!("{} · {}", profile.role.trim(), profile.org.trim())
            } else if !profile.role.trim().is_empty() {
                profile.role.trim().to_owned()
            } else {
                String::new()
            };

            if let Some((cur_dom, cur_name, cur_sum, cur_aliases_json)) = existing {
                let new_dom = if is_private_profile {
                    if policy_is_private_domain(&cur_dom) {
                        cur_dom
                    } else {
                        profile
                            .domain
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("personal:life")
                            .to_owned()
                    }
                } else if policy_is_private_domain(&cur_dom) {
                    // Never silently downgrade an existing private entity to work:*.
                    cur_dom
                } else {
                    profile
                        .domain
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or(cur_dom)
                };
                let new_name = if profile.name.trim().is_empty() {
                    cur_name
                } else {
                    profile.name.trim().to_owned()
                };
                let new_summary = if summary_text.is_empty() {
                    cur_sum
                } else {
                    summary_text.clone()
                };
                let mut aliases: Vec<String> =
                    serde_json::from_str(&cur_aliases_json).unwrap_or_default();
                let mut seen: HashSet<String> = aliases
                    .iter()
                    .map(|a| a.trim().to_ascii_lowercase())
                    .collect();
                for a in &profile.aliases {
                    let trimmed = a.trim();
                    let norm = trimmed.to_ascii_lowercase();
                    if !trimmed.is_empty()
                        && !GENERIC_ALIAS_TERMS.contains(&norm.as_str())
                        && seen.insert(norm)
                    {
                        aliases.push(trimmed.to_owned());
                    }
                }
                let aliases_json = serde_json::to_string(&aliases).unwrap_or_else(|_| "[]".into());
                tx.execute(
                    "UPDATE entities SET domain=?1, name=?2, summary=?3, aliases_json=?4, updated_at=?5 WHERE id=?6",
                    params![new_dom, new_name, new_summary, aliases_json, now, id],
                )?;
                report.profiles_updated += 1;
            } else {
                let dom = if is_private_profile {
                    profile
                        .domain
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("personal:life")
                        .to_owned()
                } else {
                    profile
                        .domain
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("work:main")
                        .to_owned()
                };
                let name = if profile.name.trim().is_empty() {
                    entity_tail_slug(&id).unwrap_or(&id).to_owned()
                } else {
                    profile.name.trim().to_owned()
                };
                let mut aliases = Vec::new();
                let mut seen = HashSet::new();
                for a in &profile.aliases {
                    let trimmed = a.trim();
                    let norm = trimmed.to_ascii_lowercase();
                    if !trimmed.is_empty()
                        && !GENERIC_ALIAS_TERMS.contains(&norm.as_str())
                        && seen.insert(norm)
                    {
                        aliases.push(trimmed.to_owned());
                    }
                }
                let aliases_json = serde_json::to_string(&aliases).unwrap_or_else(|_| "[]".into());
                tx.execute(
                    "INSERT INTO entities(id, kind, domain, name, summary, aliases_json, updated_at)
                     VALUES(?1, 'person', ?2, ?3, ?4, ?5, ?6)",
                    params![id, dom, name, summary_text, aliases_json, now],
                )?;
                report.profiles_created += 1;
            }

            // Record curated marker in human_overrides (verdict='confirm') unless user already
            // set a stricter manual override ('override' or 'noise').
            if !summary_text.is_empty() {
                let target_key = format!("entity:{id}");
                let existing_verdict: Option<String> = tx
                    .query_row(
                        "SELECT verdict FROM human_overrides WHERE target_key=?1",
                        [&target_key],
                        |r| r.get(0),
                    )
                    .optional()?;
                if existing_verdict.is_none()
                    || existing_verdict.as_deref() == Some("confirm")
                {
                    tx.execute(
                        "INSERT INTO human_overrides(target_key, target_kind, verdict, override_lifecycle, pin_canonical, note, updated_at)
                         VALUES(?1, 'entity', 'confirm', NULL, 0, ?2, ?3)
                         ON CONFLICT(target_key) DO UPDATE SET
                           note = excluded.note,
                           updated_at = excluded.updated_at",
                        params![target_key, summary_text, now],
                    )?;
                }
            }
        }

        // 3. Curated macro relations.
        for entry in &cfg.relations {
            let rel_kind = RelationKind::parse(&entry.rel).ok_or_else(|| {
                StoreError::Invalid(format!(
                    "macro-relations.yaml: invalid relation kind `{}` ({} -> {})",
                    entry.rel, entry.src, entry.dst
                ))
            })?;
            let src = follow_merge_map(&merges, entry.src.trim()).to_owned();
            let dst = follow_merge_map(&merges, entry.dst.trim()).to_owned();
            if src.is_empty() || dst.is_empty() || src == dst {
                report.relations_skipped += 1;
                continue;
            }
            let src_domain: Option<String> = tx
                .query_row("SELECT domain FROM entities WHERE id=?1", [&src], |r| {
                    r.get(0)
                })
                .optional()?;
            let dst_domain: Option<String> = tx
                .query_row("SELECT domain FROM entities WHERE id=?1", [&dst], |r| {
                    r.get(0)
                })
                .optional()?;
            let (Some(src_dom), Some(dst_dom)) = (src_domain, dst_domain) else {
                report.relations_skipped += 1;
                report.warnings.push(format!(
                    "skipped relation {} --[{}]--> {}: missing endpoint entity in KB",
                    src,
                    rel_kind.as_str(),
                    dst
                ));
                continue;
            };
            let explicit_vis = if entry.private {
                Some("private_self")
            } else {
                entry.visibility.as_deref()
            };
            let visibility = normalize_visibility(explicit_vis, rel_kind, &src_dom, &dst_dom)?;
            let ev_art = match entry
                .evidence_artifact
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(aid) => {
                    let exists: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM artifacts WHERE id=?1)",
                        [aid],
                        |r| r.get(0),
                    )?;
                    if exists {
                        Some(aid.to_owned())
                    } else {
                        report.warnings.push(format!(
                            "relation {} --[{}]--> {}: evidence_artifact `{aid}` not found in DB, stored without artifact binding",
                            src,
                            rel_kind.as_str(),
                            dst
                        ));
                        None
                    }
                }
                None => None,
            };

            let weight = if entry.weight.is_finite() && entry.weight > 0.0 {
                entry.weight
            } else {
                1.0
            };
            let mut meta_obj = serde_json::Map::new();
            meta_obj.insert("curated".into(), serde_json::Value::Bool(true));
            meta_obj.insert(
                "visibility".into(),
                serde_json::Value::String(visibility.clone()),
            );
            meta_obj.insert(
                "note".into(),
                serde_json::Value::String(entry.note.trim().to_owned()),
            );
            meta_obj.insert(
                "source".into(),
                serde_json::Value::String("macro_relations".into()),
            );
            if visibility == "private_self" {
                meta_obj.insert("private".into(), serde_json::Value::Bool(true));
            }

            upsert_relation_tx(
                tx,
                &RelationInput {
                    src,
                    dst,
                    rel: rel_kind.as_str().into(),
                    weight,
                    confidence: RelationConfidence::Curated,
                    evidence_artifact: ev_art,
                    evidence_quote: entry.evidence_quote.trim().to_owned(),
                    meta_json: serde_json::Value::Object(meta_obj).to_string(),
                    observed_at: now.clone(),
                },
            )?;
            report.relations_upserted += 1;
        }

        Ok(report)
    })
}

/// Deterministically materializes person/org/project/workstream skeleton edges from canonical
/// non-private artifacts, headers, and existing authored/collaborates links.
pub fn materialize_skeleton(store: &Store) -> Result<OntologyReport, StoreError> {
    store.transaction(|tx| {
        let mut report = OntologyReport::default();
        let merges = load_entity_merges_map(tx)?;
        let mut people_index = load_person_lookup(tx)?;
        let mut org_index = load_org_lookup(tx)?;
        let known_entities = load_entity_kinds(tx)?;
        let mut interacts_acc: HashMap<(String, String), (f64, String, String, String)> =
            HashMap::new();

        // 1. Scan canonical, non-private, non-DM mail and chat artifacts (chunk ordinal 0).
        let mut stmt = tx.prepare(
            "SELECT a.id, a.kind, a.domain, a.entity_id, a.title, a.mtime, c.raw_text
             FROM artifacts a
             JOIN chunks c ON c.artifact_id = a.id AND c.ordinal = 0
             WHERE a.lifecycle = 'canonical'
               AND a.sensitivity != 'private_self'
               AND a.domain NOT IN ('study:personal', 'self')
               AND a.domain NOT LIKE 'personal:%'
               AND a.kind IN ('feishu_mail', 'feishu_chat', 'feishu_doc', 'feishu_wiki', 'git_pr', 'git_issue', 'git_activity', 'project_event')
               AND NOT EXISTS(
                 SELECT 1 FROM human_overrides h
                 WHERE h.target_key IN ('doc:'||a.id,'artifact:'||a.id,a.id)
                   AND h.verdict = 'noise'
               )",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        for (aid, kind, domain, entity_id, title, mtime, text) in rows {
            report.scanned_artifacts += 1;
            let ts = format_mtime_date(mtime);
            let target_entity = entity_id
                .as_deref()
                .filter(|eid| {
                    known_entities
                        .get(*eid)
                        .is_some_and(|k| !matches!(k.as_str(), "person" | "domain"))
                })
                .map(str::to_owned);

            if kind == "feishu_mail" {
                let mail = parse_mail_headers(&text);
                let mut participants: Vec<(String, f64, &str)> = Vec::new();
                for (raw_name, email, role_weight, role_name) in mail.all_entries() {
                    let Some(pid) = resolve_or_create_person(
                        tx,
                        &merges,
                        &mut people_index,
                        &raw_name,
                        &domain,
                        &ts,
                        &mut report,
                    )?
                    else {
                        continue;
                    };
                    if let Some(corp_domain) = email
                        .as_deref()
                        .and_then(extract_corporate_domain)
                        && let Some(org_id) = resolve_or_create_org_for_domain(
                            tx,
                            &mut org_index,
                            &corp_domain,
                            &domain,
                            &ts,
                            &mut report,
                        )?
                    {
                        upsert_relation_tx(
                            tx,
                            &RelationInput {
                                src: pid.clone(),
                                dst: org_id,
                                rel: "belongs_to".into(),
                                weight: 1.0,
                                confidence: RelationConfidence::Observed,
                                evidence_artifact: Some(aid.clone()),
                                evidence_quote: format!("mail header <@{corp_domain}> · {title}"),
                                meta_json: serde_json::json!({"email_domain": corp_domain})
                                    .to_string(),
                                observed_at: ts.clone(),
                            },
                        )?;
                        report.belongs_to_edges += 1;
                    }
                    if let Some(eid) = &target_entity {
                        upsert_relation_tx(
                            tx,
                            &RelationInput {
                                src: pid.clone(),
                                dst: eid.clone(),
                                rel: "participates_in".into(),
                                weight: role_weight,
                                confidence: RelationConfidence::Observed,
                                evidence_artifact: Some(aid.clone()),
                                evidence_quote: format!("{role_name} · {title}"),
                                meta_json: serde_json::json!({"role": role_name}).to_string(),
                                observed_at: ts.clone(),
                            },
                        )?;
                        report.participates_in_edges += 1;
                    }
                    if participants.len() < MAX_PARTICIPANTS_PER_ITEM
                        && !participants.iter().any(|(existing, _, _)| existing == &pid)
                    {
                        participants.push((pid, role_weight, role_name));
                    }
                }
                // Sender interacts with each direct recipient/cc; avoid all-to-all CC noise.
                if let Some((sender_id, _, _)) = participants.first() {
                    for (peer_id, w, _) in participants.iter().skip(1) {
                        accumulate_interaction(
                            &mut interacts_acc,
                            sender_id,
                            peer_id,
                            *w,
                            &aid,
                            &title,
                            &ts,
                        );
                    }
                }
            } else if kind == "feishu_chat" {
                let speakers = parse_chat_speakers(&text);
                let mut speaker_ids = Vec::new();
                for name in speakers.into_iter().take(MAX_PARTICIPANTS_PER_ITEM) {
                    let Some(pid) = resolve_or_create_person(
                        tx,
                        &merges,
                        &mut people_index,
                        &name,
                        &domain,
                        &ts,
                        &mut report,
                    )?
                    else {
                        continue;
                    };
                    if let Some(eid) = &target_entity {
                        upsert_relation_tx(
                            tx,
                            &RelationInput {
                                src: pid.clone(),
                                dst: eid.clone(),
                                rel: "participates_in".into(),
                                weight: 0.8,
                                confidence: RelationConfidence::Observed,
                                evidence_artifact: Some(aid.clone()),
                                evidence_quote: format!("chat active speaker · {title}"),
                                meta_json: serde_json::json!({"role": "chat_speaker"}).to_string(),
                                observed_at: ts.clone(),
                            },
                        )?;
                        report.participates_in_edges += 1;
                    }
                    if !speaker_ids.contains(&pid) {
                        speaker_ids.push(pid);
                    }
                }
                for i in 0..speaker_ids.len() {
                    for j in (i + 1)..speaker_ids.len() {
                        accumulate_interaction(
                            &mut interacts_acc,
                            &speaker_ids[i],
                            &speaker_ids[j],
                            0.5,
                            &aid,
                            &title,
                            &ts,
                        );
                    }
                }
            } else if matches!(
                kind.as_str(),
                "feishu_doc" | "feishu_wiki" | "git_pr" | "git_issue" | "git_activity" | "project_event"
            ) {
                let people = parse_structured_doc_people(&text, &kind);
                let mut participant_ids = Vec::new();
                for (raw_name, role_name, role_weight) in
                    people.into_iter().take(MAX_PARTICIPANTS_PER_ITEM)
                {
                    let Some(pid) = resolve_or_create_person(
                        tx,
                        &merges,
                        &mut people_index,
                        &raw_name,
                        &domain,
                        &ts,
                        &mut report,
                    )?
                    else {
                        continue;
                    };
                    if let Some(eid) = &target_entity {
                        upsert_relation_tx(
                            tx,
                            &RelationInput {
                                src: pid.clone(),
                                dst: eid.clone(),
                                rel: "participates_in".into(),
                                weight: role_weight,
                                confidence: RelationConfidence::Observed,
                                evidence_artifact: Some(aid.clone()),
                                evidence_quote: format!("{role_name} · {title}"),
                                meta_json: serde_json::json!({
                                    "role": role_name,
                                    "via": kind,
                                })
                                .to_string(),
                                observed_at: ts.clone(),
                            },
                        )?;
                        report.participates_in_edges += 1;
                    }
                    if !participant_ids.contains(&pid) {
                        participant_ids.push(pid);
                    }
                }
                for i in 0..participant_ids.len() {
                    for j in (i + 1)..participant_ids.len() {
                        accumulate_interaction(
                            &mut interacts_acc,
                            &participant_ids[i],
                            &participant_ids[j],
                            0.4,
                            &aid,
                            &title,
                            &ts,
                        );
                    }
                }
            }
        }

        // 2. Materialize accumulated person <-> person interaction edges (undirected canonical pair).
        for ((a, b), (weight, aid, title, ts)) in interacts_acc {
            let scaled = (1.0 + weight.ln_1p()).min(10.0);
            upsert_relation_tx(
                tx,
                &RelationInput {
                    src: a,
                    dst: b,
                    rel: "interacts_with".into(),
                    weight: (scaled * 100.0).round() / 100.0,
                    confidence: RelationConfidence::Observed,
                    evidence_artifact: Some(aid),
                    evidence_quote: title,
                    meta_json: serde_json::json!({"raw_weight": weight}).to_string(),
                    observed_at: ts,
                },
            )?;
            report.interacts_with_edges += 1;
        }

        // 3. Lift existing authored_by / collaborates_on (artifact <-> person) onto entity level.
        let mut lift_stmt = tx.prepare(
            "SELECT r.dst, a.entity_id, a.id, a.title, a.mtime, r.weight
             FROM relations r
             JOIN artifacts a ON a.id = r.src
             JOIN entities p ON p.id = r.dst AND p.kind = 'person'
             JOIN entities target ON target.id = a.entity_id AND target.kind NOT IN ('person','domain')
             WHERE r.rel = 'authored_by'
               AND a.lifecycle = 'canonical'
               AND a.sensitivity != 'private_self'
               AND a.kind != 'feishu_dm'
               AND a.domain NOT IN ('study:personal', 'self')
               AND a.domain NOT LIKE 'personal:%'
             UNION ALL
             SELECT r.src, a.entity_id, a.id, a.title, a.mtime, r.weight
             FROM relations r
             JOIN artifacts a ON a.id = r.dst
             JOIN entities p ON p.id = r.src AND p.kind = 'person'
             JOIN entities target ON target.id = a.entity_id AND target.kind NOT IN ('person','domain')
             WHERE r.rel = 'collaborates_on'
               AND a.lifecycle = 'canonical'
               AND a.sensitivity != 'private_self'
               AND a.kind != 'feishu_dm'
               AND a.domain NOT IN ('study:personal', 'self')
               AND a.domain NOT LIKE 'personal:%'",
        )?;
        let lifted = lift_stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, f64>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(lift_stmt);

        for (pid, eid, aid, title, mtime, weight) in lifted {
            upsert_relation_tx(
                tx,
                &RelationInput {
                    src: pid,
                    dst: eid,
                    rel: "participates_in".into(),
                    weight: weight.max(0.6),
                    confidence: RelationConfidence::Observed,
                    evidence_artifact: Some(aid),
                    evidence_quote: title,
                    meta_json: serde_json::json!({"via": "artifact_author"}).to_string(),
                    observed_at: format_mtime_date(mtime),
                },
            )?;
            report.participates_in_edges += 1;
        }

        // Also promote person -> repo collaborates_on edges directly.
        let mut repo_stmt = tx.prepare(
            "SELECT r.src, r.dst, r.weight
             FROM relations r
             JOIN entities p ON p.id = r.src AND p.kind = 'person'
             JOIN entities repo ON repo.id = r.dst AND repo.kind = 'repo'
             WHERE r.rel = 'collaborates_on'",
        )?;
        let repo_edges = repo_stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, f64>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(repo_stmt);

        for (pid, rid, weight) in repo_edges {
            upsert_relation_tx(
                tx,
                &RelationInput {
                    src: pid,
                    dst: rid,
                    rel: "participates_in".into(),
                    weight: weight.max(0.8),
                    confidence: RelationConfidence::Observed,
                    evidence_artifact: None,
                    evidence_quote: "repo commit collaborator".into(),
                    meta_json: serde_json::json!({"via": "repo_commit"}).to_string(),
                    observed_at: String::new(),
                },
            )?;
            report.participates_in_edges += 1;
        }

        // Promote artifact -> repo `links_repo` onto project/org -> repo `owns_repo`.
        let mut links_repo_stmt = tx.prepare(
            "SELECT DISTINCT a.entity_id, r.dst, a.id, a.title, a.mtime
             FROM relations r
             JOIN artifacts a ON a.id = r.src
             JOIN entities src_e ON src_e.id = a.entity_id AND src_e.kind IN ('project','org','program','workstream')
             JOIN entities dst_e ON dst_e.id = r.dst AND dst_e.kind = 'repo'
             WHERE r.rel = 'links_repo'
               AND a.lifecycle = 'canonical'
               AND a.sensitivity != 'private_self'
               AND a.domain NOT IN ('study:personal', 'self')
               AND a.domain NOT LIKE 'personal:%'",
        )?;
        let linked_repos = links_repo_stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(links_repo_stmt);
        for (src_eid, repo_id, aid, title, mtime) in linked_repos {
            upsert_relation_tx(
                tx,
                &RelationInput {
                    src: src_eid,
                    dst: repo_id,
                    rel: "owns_repo".into(),
                    weight: 0.75,
                    confidence: RelationConfidence::Observed,
                    evidence_artifact: Some(aid),
                    evidence_quote: title,
                    meta_json: serde_json::json!({"via": "links_repo"}).to_string(),
                    observed_at: format_mtime_date(mtime),
                },
            )?;
        }

        // 4. Infer org/program -> workstream links from `<org_slug>-<substream>` naming pattern.
        let mut org_rows = tx
            .prepare("SELECT id, domain FROM entities WHERE kind IN ('org','program')")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        org_rows.sort();
        let proj_rows = tx
            .prepare(
                "SELECT id, domain, name FROM entities WHERE kind IN ('project','workstream')",
            )?
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        for (org_id, org_domain) in &org_rows {
            let Some(org_slug) = entity_tail_slug(org_id) else {
                continue;
            };
            if org_slug.len() < 3 {
                continue;
            }
            for (proj_id, proj_domain, proj_name) in &proj_rows {
                if proj_domain != org_domain || proj_id == org_id {
                    continue;
                }
                let proj_slug = entity_tail_slug(proj_id).unwrap_or("");
                let name_lower = proj_name.to_ascii_lowercase();
                let matches_prefix = proj_slug.starts_with(&format!("{org_slug}-"))
                    || proj_slug.starts_with(&format!("{org_slug}_"))
                    || name_lower.starts_with(&format!("{org_slug}-"))
                    || name_lower.starts_with(&format!("{org_slug}_"));
                if matches_prefix {
                    upsert_relation_tx(
                        tx,
                        &RelationInput {
                            src: org_id.clone(),
                            dst: proj_id.clone(),
                            rel: "owns_workstream".into(),
                            weight: 0.85,
                            confidence: RelationConfidence::Inferred,
                            evidence_artifact: None,
                            evidence_quote: format!(
                                "workstream prefix '{org_slug}-' matched '{proj_name}'"
                            ),
                            meta_json: serde_json::json!({"rule": "slug_prefix"}).to_string(),
                            observed_at: String::new(),
                        },
                    )?;
                    report.workstream_edges += 1;
                }
            }
        }

        // 4.5 Deterministically enrich stub person summaries from scoped graph facts (0-LLM).
        report.stub_summaries_enriched = enrich_stub_person_summaries_tx(tx)?;

        // 5. Collect summary distributions and generic-alias pollution audit.
        report.entity_counts = count_by_column(tx, "entities", "kind")?;
        report.relation_counts = count_by_column(tx, "relations", "rel")?;
        report.alias_warnings = detect_generic_aliases_conn(tx)?;
        Ok(report)
    })
}

fn format_channel_label(kind: &str) -> &'static str {
    match kind {
        "feishu_mail" => "邮件",
        "feishu_chat" => "飞书群",
        "feishu_doc" | "feishu_wiki" => "飞书文档",
        "git_pr" | "git_issue" | "git_activity" | "git_commit" => "Git",
        "project_event" | "sdlc_item" => "项目动态",
        _ => "文档",
    }
}

fn format_domain_label(domain: &str) -> String {
    if let Some(proj) = domain.strip_prefix("work:project:") {
        return proj.to_owned();
    }
    if let Some(rest) = domain.strip_prefix("work:") {
        return rest.to_owned();
    }
    domain.to_owned()
}

fn is_private_entity_or_domain(id: &str, domain: &str) -> bool {
    id.starts_with("ent:person:life:")
        || domain == "self"
        || domain.starts_with("personal:")
        || domain == "personal"
        || domain.starts_with("study:")
        || domain == "study"
}

struct PersonSummaryFacts<'a> {
    domain: &'a str,
    roster_desc: Option<&'a str>,
    orgs: &'a [String],
    projects: &'a [String],
    peer_count: usize,
    channels: &'a [String],
    evidence_count: usize,
    relation_count: usize,
}

fn compose_person_summary(f: &PersonSummaryFacts<'_>) -> Option<String> {
    if f.roster_desc.is_none()
        && f.orgs.is_empty()
        && f.projects.is_empty()
        && f.peer_count == 0
        && f.evidence_count == 0
        && f.relation_count == 0
    {
        return None;
    }

    let mut parts: Vec<String> = Vec::new();
    if let Some(rd) = f.roster_desc.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(rd.to_owned());
    } else if !f.orgs.is_empty() {
        let org_list: Vec<&str> = f.orgs.iter().take(2).map(String::as_str).collect();
        parts.push(format!("{}成员", org_list.join(" / ")));
    }

    if !f.projects.is_empty() {
        let shown: Vec<&str> = f.projects.iter().take(2).map(String::as_str).collect();
        if f.projects.len() > 2 {
            parts.push(format!("参与{}等{}个项目", shown.join("、"), f.projects.len()));
        } else {
            parts.push(format!("参与{}", shown.join("、")));
        }
    }

    let ch_str = if f.channels.is_empty() {
        String::new()
    } else {
        f.channels.iter().take(2).cloned().collect::<Vec<_>>().join("/")
    };
    let count_n = f.evidence_count.max(f.relation_count);

    if f.peer_count > 0 && !ch_str.is_empty() && count_n > 0 {
        parts.push(format!("与{}人经{ch_str}协作（{count_n}条记录）", f.peer_count));
    } else if !ch_str.is_empty() && count_n > 0 {
        parts.push(format!("经{ch_str}关联{count_n}条协作记录"));
    } else if f.peer_count > 0 {
        parts.push(format!("与{}位成员有协作记录（{count_n}条关系）", f.peer_count));
    } else if count_n > 0 {
        parts.push(format!("关联{count_n}条本体协作记录"));
    }

    if parts.is_empty() {
        return None;
    }
    let mut summary = parts.join("；");
    if summary.chars().count() < 12 {
        let dlabel = format_domain_label(f.domain);
        if !dlabel.is_empty() {
            summary = format!("{dlabel}域协作者；{summary}");
        }
    }
    Some(summary)
}

/// Deterministically enriches placeholder person summaries (`协作者（本体骨架抽取）`, `在册成员%`,
/// or empty) from scoped ontology relations, roster/bookings, and evidence channels.
/// Never overwrites curated or non-stub summaries, and strictly prevents private-to-work leakage.
fn enrich_stub_person_summaries_tx(tx: &rusqlite::Transaction<'_>) -> Result<u64, StoreError> {
    let mut stub_stmt = tx.prepare(
        "SELECT id, domain
         FROM entities
         WHERE kind = 'person'
           AND id != 'ent:person:owner'
           AND (
             summary IS NULL
             OR trim(summary) = ''
             OR summary = '协作者（本体骨架抽取）'
             OR summary LIKE '在册成员%'
           )
         ORDER BY id ASC",
    )?;
    let stubs = stub_stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stub_stmt);

    if stubs.is_empty() {
        return Ok(0);
    }

    let has_roster_table: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='work_people_roster')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let has_bookings_table: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='work_staffing_bookings')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);

    let mut rel_stmt = tx.prepare(
        "SELECT r.rel, r.weight, r.evidence_artifact, r.meta_json,
                e2.id, e2.kind, e2.domain, e2.name,
                a.kind, a.domain, a.sensitivity
         FROM relations r
         JOIN entities e2 ON e2.id = CASE WHEN r.src = ?1 THEN r.dst ELSE r.src END
         LEFT JOIN artifacts a ON a.id = r.evidence_artifact
         WHERE r.src = ?1 OR r.dst = ?1",
    )?;

    let mut enriched = 0u64;
    for (pid, domain) in stubs {
        let is_work = domain.starts_with("work:") && !is_private_entity_or_domain(&pid, &domain);

        // Optional roster/staffing context for work persons.
        let mut roster_desc: Option<String> = None;
        let mut booking_projects: Vec<String> = Vec::new();
        if is_work && has_roster_table {
            let roster_row: Option<(String, String, String, String)> = tx
                .query_row(
                    "SELECT person_key, coalesce(org,''), coalesce(dept,''), coalesce(role_title,'')
                     FROM work_people_roster WHERE entity_id = ?1 LIMIT 1",
                    [&pid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            if let Some((pkey, org, dept, role_title)) = roster_row {
                let mut rparts = Vec::new();
                let od = match (org.trim(), dept.trim()) {
                    ("", "") => String::new(),
                    (o, "") => o.to_owned(),
                    ("", d) => d.to_owned(),
                    (o, d) if o.eq_ignore_ascii_case(d) => o.to_owned(),
                    (o, d) => format!("{o}/{d}"),
                };
                if !od.is_empty() {
                    rparts.push(od);
                }
                if !role_title.trim().is_empty() {
                    rparts.push(role_title.trim().to_owned());
                }
                if !rparts.is_empty() {
                    roster_desc = Some(rparts.join(" · "));
                }
                if has_bookings_table {
                    let mut bstmt = tx.prepare(
                        "SELECT DISTINCT project_name FROM work_staffing_bookings
                         WHERE person_key = ?1 AND trim(coalesce(project_name,'')) != ''
                         ORDER BY end_date DESC, project_name ASC LIMIT 4",
                    )?;
                    let brows = bstmt
                        .query_map([&pkey], |r| r.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    booking_projects.extend(brows);
                }
            }
        }

        let mut org_weights: HashMap<String, f64> = HashMap::new();
        let mut proj_scores: HashMap<String, (i32, f64)> = HashMap::new();
        let mut peers: HashSet<String> = HashSet::new();
        let mut channel_counts: HashMap<&'static str, usize> = HashMap::new();
        let mut evidence_ids: HashSet<String> = HashSet::new();
        let mut relation_count = 0usize;

        let rows = rel_stmt
            .query_map([&pid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, Option<String>>(10)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        for (
            rel,
            weight,
            ev_art,
            meta_json,
            peer_id,
            peer_kind,
            peer_domain,
            peer_name,
            art_kind,
            art_domain,
            art_sens,
        ) in rows
        {
            if is_work {
                if is_private_entity_or_domain(&peer_id, &peer_domain) {
                    continue;
                }
                if rel.eq_ignore_ascii_case("family_of")
                    || meta_json.to_ascii_lowercase().contains("private_self")
                {
                    continue;
                }
                if art_sens.as_deref() == Some("private_self")
                    || art_domain
                        .as_deref()
                        .is_some_and(|d| is_private_entity_or_domain("", d))
                {
                    continue;
                }
            }
            relation_count += 1;
            if let Some(ref ea) = ev_art
                && !ea.trim().is_empty()
            {
                evidence_ids.insert(ea.clone());
            }
            if let Some(ref ak) = art_kind {
                *channel_counts.entry(format_channel_label(ak)).or_insert(0) += 1;
            }

            let pname = peer_name.trim();
            match (rel.as_str(), peer_kind.as_str()) {
                ("belongs_to", "org") if !pname.is_empty() => {
                    org_weights
                        .entry(pname.to_owned())
                        .and_modify(|w| *w = w.max(weight))
                        .or_insert(weight);
                }
                (
                    "owns_workstream" | "role_in" | "delivers" | "participates_in",
                    "project" | "workstream" | "program" | "deliverable" | "repo",
                ) if !pname.is_empty() => {
                    let prio = match rel.as_str() {
                        "owns_workstream" => 4,
                        "role_in" => 3,
                        "delivers" => 2,
                        _ => 1,
                    };
                    proj_scores
                        .entry(pname.to_owned())
                        .and_modify(|(p, w)| {
                            *p = (*p).max(prio);
                            *w += weight;
                        })
                        .or_insert((prio, weight));
                }
                ("interacts_with", "person") => {
                    peers.insert(peer_id);
                }
                _ => {}
            }
        }

        let mut orgs: Vec<(String, f64)> = org_weights.into_iter().collect();
        orgs.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        let org_names: Vec<String> = orgs.into_iter().map(|(n, _)| n).collect();

        let mut projs: Vec<(String, (i32, f64))> = proj_scores.into_iter().collect();
        projs.sort_by(|a, b| {
            b.1.0
                .cmp(&a.1.0)
                .then_with(|| {
                    b.1.1
                        .partial_cmp(&a.1.1)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.0.cmp(&b.0))
        });
        let mut proj_names: Vec<String> = projs.into_iter().map(|(n, _)| n).collect();
        for bp in booking_projects {
            if !proj_names.contains(&bp) {
                proj_names.push(bp);
            }
        }

        let mut chs: Vec<(&'static str, usize)> = channel_counts.into_iter().collect();
        chs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let ch_names: Vec<String> = chs.into_iter().map(|(k, _)| k.to_owned()).collect();

        if let Some(summary) = compose_person_summary(&PersonSummaryFacts {
            domain: &domain,
            roster_desc: roster_desc.as_deref(),
            orgs: &org_names,
            projects: &proj_names,
            peer_count: peers.len(),
            channels: &ch_names,
            evidence_count: evidence_ids.len(),
            relation_count,
        }) {
            tx.execute(
                "UPDATE entities SET summary = ?1 WHERE id = ?2",
                params![summary, pid],
            )?;
            enriched += 1;
        }
    }
    drop(rel_stmt);
    Ok(enriched)
}

/// Backfills entity-level relations (`owns_project`, `collaborates_on`, `owns_repo`, etc.)
/// from a frozen legacy TypeScript `kb.sqlite` database opened strictly read-only.
pub fn backfill_legacy_graph_edges(
    legacy_path: &Path,
    store: &Store,
) -> Result<LegacyBackfillReport, StoreError> {
    if !legacy_path.exists() {
        return Err(StoreError::Missing(legacy_path.to_path_buf()));
    }
    let legacy = Connection::open_with_flags(
        legacy_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    legacy.execute_batch("PRAGMA query_only = ON;")?;
    let has_table: bool = legacy.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='graph_edges')",
        [],
        |r| r.get(0),
    )?;
    if !has_table {
        return Ok(LegacyBackfillReport::default());
    }

    let mut stmt = legacy.prepare(
        "SELECT src, dst, rel, weight FROM graph_edges
         WHERE rel IN (
           'owns_project','collaborates_on','owns_repo','belongs_to','participates_in',
           'role_in','client_of','partner_of','competes_with','delivers','blocks',
           'depends_on','conflicts_with','mitigates','interacts_with','owns_workstream'
         )",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, f64>(3).unwrap_or(1.0),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    drop(legacy);

    store.transaction(|tx| {
        let mut report = LegacyBackfillReport::default();
        let mut domains: HashMap<String, String> = HashMap::new();
        {
            let mut e_stmt = tx.prepare("SELECT id, domain FROM entities")?;
            let iter =
                e_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for item in iter {
                let (id, dom) = item?;
                domains.insert(id, dom);
            }
        }
        let merges = load_entity_merges_map(tx)?;

        for (raw_src, raw_dst, rel, weight) in rows {
            report.scanned_edges += 1;
            let src = follow_merge_map(&merges, &raw_src);
            let dst = follow_merge_map(&merges, &raw_dst);
            if src == dst {
                continue;
            }
            let (Some(src_dom), Some(dst_dom)) = (domains.get(src), domains.get(dst)) else {
                report.skipped_missing_entity += 1;
                continue;
            };
            if is_private_domain(src_dom) || is_private_domain(dst_dom) {
                report.skipped_private += 1;
                continue;
            }
            upsert_relation_tx(
                tx,
                &RelationInput {
                    src: src.to_owned(),
                    dst: dst.to_owned(),
                    rel: rel.clone(),
                    weight: weight.max(0.5),
                    confidence: RelationConfidence::Observed,
                    evidence_artifact: None,
                    evidence_quote: format!("backfilled from legacy graph_edges ({rel})"),
                    meta_json: serde_json::json!({"source": "legacy_graph_edges"}).to_string(),
                    observed_at: String::new(),
                },
            )?;
            report.imported_edges += 1;
            *report.by_rel.entry(rel).or_insert(0) += 1;
        }
        Ok(report)
    })
}

/// Removes generic technical aliases (e.g. `FMS`, `Scheduler`, `API`) from `org`/`project`
/// entities so they stop causing cross-project routing pollution.
pub fn clean_generic_aliases(store: &Store) -> Result<Vec<AliasWarning>, StoreError> {
    store.transaction(|tx| {
        let warnings = detect_generic_aliases_conn(tx)?;
        if warnings.is_empty() {
            return Ok(warnings);
        }
        let mut by_entity: HashMap<String, HashSet<String>> = HashMap::new();
        for w in &warnings {
            by_entity
                .entry(w.entity_id.clone())
                .or_default()
                .insert(w.generic_alias.trim().to_ascii_lowercase());
        }
        for (eid, bad) in by_entity {
            let Some(raw_json): Option<String> = tx
                .query_row(
                    "SELECT aliases_json FROM entities WHERE id=?1",
                    [&eid],
                    |r| r.get(0),
                )
                .optional()?
            else {
                continue;
            };
            let aliases: Vec<String> = serde_json::from_str(&raw_json).unwrap_or_default();
            let cleaned: Vec<String> = aliases
                .into_iter()
                .filter(|a| !bad.contains(&a.trim().to_ascii_lowercase()))
                .collect();
            let cleaned_json = serde_json::to_string(&cleaned).unwrap_or_else(|_| "[]".into());
            tx.execute(
                "UPDATE entities SET aliases_json=?1 WHERE id=?2",
                params![cleaned_json, eid],
            )?;
        }
        Ok(warnings)
    })
}

/// Merges `alias_id` into `canonical_id`, rewriting relations and artifact/chunk/event/claim/view
/// foreign references, migrating entity/relation overrides, and recording an audit row in `entity_merges`.
pub fn merge_entity(
    store: &Store,
    alias_id: &str,
    canonical_id: &str,
    reason: &str,
    confidence: RelationConfidence,
    evidence_artifact: Option<&str>,
) -> Result<bool, StoreError> {
    let report = merge_entity_detailed(
        store,
        alias_id,
        canonical_id,
        reason,
        confidence,
        evidence_artifact,
    )?;
    Ok(report.merged)
}

/// Controlled entity merge returning exact row migration counts across all referencing tables.
pub fn merge_entity_detailed(
    store: &Store,
    alias_id: &str,
    canonical_id: &str,
    reason: &str,
    confidence: RelationConfidence,
    evidence_artifact: Option<&str>,
) -> Result<EntityMergeReport, StoreError> {
    let now = current_utc_rfc3339();
    store.transaction(|tx| {
        merge_entity_tx_detailed(
            tx,
            alias_id,
            canonical_id,
            reason,
            confidence,
            evidence_artifact,
            &now,
        )
    })
}

/// Read-only dry-run preview of merging `alias_id` into `canonical_id`.
pub fn preview_merge_entity(
    pool: &ReadPool,
    alias_id: &str,
    canonical_id: &str,
) -> Result<EntityMergeReport, StoreError> {
    let conn = pool.connection()?;
    let alias_id = alias_id.trim();
    let canonical_id = canonical_id.trim();
    if alias_id.is_empty()
        || canonical_id.is_empty()
        || alias_id == canonical_id
        || alias_id == "ent:person:owner"
    {
        return Ok(EntityMergeReport {
            dry_run: true,
            alias_id: alias_id.to_owned(),
            canonical_id: canonical_id.to_owned(),
            ..Default::default()
        });
    }
    let merges = load_entity_merges_map(&conn)?;
    let resolved_canonical = follow_merge_map(&merges, canonical_id).to_owned();
    if resolved_canonical == alias_id {
        return Ok(EntityMergeReport {
            dry_run: true,
            alias_id: alias_id.to_owned(),
            canonical_id: resolved_canonical,
            ..Default::default()
        });
    }
    let Some(alias_ent) = conn
        .query_row(
            "SELECT id,kind,domain,name,summary,aliases_json FROM entities WHERE id=?1",
            [alias_id],
            row_to_entity,
        )
        .optional()?
    else {
        return Ok(EntityMergeReport {
            dry_run: true,
            alias_id: alias_id.to_owned(),
            canonical_id: resolved_canonical,
            ..Default::default()
        });
    };
    let Some(canon_ent) = conn
        .query_row(
            "SELECT id,kind,domain,name,summary,aliases_json FROM entities WHERE id=?1",
            [&resolved_canonical],
            row_to_entity,
        )
        .optional()?
    else {
        return Ok(EntityMergeReport {
            dry_run: true,
            alias_id: alias_id.to_owned(),
            canonical_id: resolved_canonical,
            ..Default::default()
        });
    };
    if !compatible_merge_kinds(&alias_ent.kind, &canon_ent.kind)
        || is_private_domain(&alias_ent.domain) != is_private_domain(&canon_ent.domain)
    {
        return Ok(EntityMergeReport {
            dry_run: true,
            alias_id: alias_id.to_owned(),
            canonical_id: resolved_canonical,
            ..Default::default()
        });
    }
    let aliases_added = compute_added_aliases(&canon_ent, &alias_ent);
    let count_for = |table: &str| -> Result<u64, StoreError> {
        let n: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE entity_id=?1"),
            [alias_id],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u64)
    };
    let mut rel_stmt = conn.prepare("SELECT src, dst FROM relations WHERE src=?1 OR dst=?1")?;
    let mut relations_rewritten = 0u64;
    let mut self_loops_dropped = 0u64;
    for row in rel_stmt.query_map([alias_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (src, dst) = row?;
        let new_src = if src == alias_id {
            resolved_canonical.as_str()
        } else {
            src.as_str()
        };
        let new_dst = if dst == alias_id {
            resolved_canonical.as_str()
        } else {
            dst.as_str()
        };
        if new_src == new_dst {
            self_loops_dropped += 1;
        } else {
            relations_rewritten += 1;
        }
    }
    Ok(EntityMergeReport {
        merged: true,
        dry_run: true,
        alias_id: alias_id.to_owned(),
        canonical_id: resolved_canonical,
        aliases_added,
        artifacts_updated: count_for("artifacts")?,
        chunks_updated: count_for("chunks")?,
        events_updated: count_for("events")?,
        claims_updated: count_for("claims")?,
        views_updated: count_for("views")?,
        relations_rewritten,
        self_loops_dropped,
        overrides_updated: 0,
    })
}

fn compute_added_aliases(canon_ent: &Entity, alias_ent: &Entity) -> Vec<String> {
    let mut seen: HashSet<String> = canon_ent
        .aliases
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    seen.insert(canon_ent.name.trim().to_ascii_lowercase());
    let mut added = Vec::new();
    for candidate in std::iter::once(&alias_ent.name).chain(alias_ent.aliases.iter()) {
        let trimmed = candidate.trim();
        let norm = trimmed.to_ascii_lowercase();
        if !trimmed.is_empty() && !GENERIC_ALIAS_TERMS.contains(&norm.as_str()) && seen.insert(norm)
        {
            added.push(trimmed.to_owned());
        }
    }
    added
}

pub(crate) fn merge_entity_tx(
    tx: &rusqlite::Transaction<'_>,
    alias_id: &str,
    canonical_id: &str,
    reason: &str,
    confidence: RelationConfidence,
    evidence_artifact: Option<&str>,
    updated_at: &str,
) -> Result<bool, StoreError> {
    Ok(merge_entity_tx_detailed(
        tx,
        alias_id,
        canonical_id,
        reason,
        confidence,
        evidence_artifact,
        updated_at,
    )?
    .merged)
}

fn merge_entity_tx_detailed(
    tx: &rusqlite::Transaction<'_>,
    alias_id: &str,
    canonical_id: &str,
    reason: &str,
    confidence: RelationConfidence,
    evidence_artifact: Option<&str>,
    updated_at: &str,
) -> Result<EntityMergeReport, StoreError> {
    let alias_id = alias_id.trim();
    let canonical_id = canonical_id.trim();
    let effective_ts = if updated_at.trim().is_empty() {
        current_utc_rfc3339()
    } else {
        updated_at.trim().to_owned()
    };
    let empty_report = EntityMergeReport {
        merged: false,
        dry_run: false,
        alias_id: alias_id.to_owned(),
        canonical_id: canonical_id.to_owned(),
        ..Default::default()
    };
    if alias_id.is_empty()
        || canonical_id.is_empty()
        || alias_id == canonical_id
        || alias_id == "ent:person:owner"
    {
        return Ok(empty_report);
    }

    let merges = load_entity_merges_map(tx)?;
    let resolved_canonical = follow_merge_map(&merges, canonical_id).to_owned();
    if resolved_canonical == alias_id {
        return Ok(empty_report);
    }

    let Some(alias_ent) = tx
        .query_row(
            "SELECT id,kind,domain,name,summary,aliases_json FROM entities WHERE id=?1",
            [alias_id],
            row_to_entity,
        )
        .optional()?
    else {
        return Ok(empty_report);
    };
    let Some(canon_ent) = tx
        .query_row(
            "SELECT id,kind,domain,name,summary,aliases_json FROM entities WHERE id=?1",
            [&resolved_canonical],
            row_to_entity,
        )
        .optional()?
    else {
        return Ok(empty_report);
    };

    if !compatible_merge_kinds(&alias_ent.kind, &canon_ent.kind) {
        return Ok(empty_report);
    }
    if is_private_domain(&alias_ent.domain) != is_private_domain(&canon_ent.domain) {
        return Ok(empty_report);
    }

    // 1. Fold alias name + aliases into canonical entity's aliases_json.
    let aliases_added = compute_added_aliases(&canon_ent, &alias_ent);
    let mut merged_aliases: Vec<String> = canon_ent.aliases.clone();
    merged_aliases.extend(aliases_added.iter().cloned());
    let merged_aliases_json =
        serde_json::to_string(&merged_aliases).unwrap_or_else(|_| "[]".into());
    let summary = if canon_ent.summary.trim().is_empty() {
        alias_ent.summary.clone()
    } else {
        canon_ent.summary.clone()
    };
    tx.execute(
        "UPDATE entities SET aliases_json=?1, summary=?2, updated_at=?3 WHERE id=?4",
        params![
            merged_aliases_json,
            summary,
            effective_ts,
            resolved_canonical
        ],
    )?;

    // 2. Rewrite outgoing and incoming relations safely via upsert (avoiding PK conflicts
    //    and preserving earliest first_seen).
    let mut rel_stmt = tx.prepare(
        "SELECT src, dst, rel, weight, confidence, evidence_artifact, evidence_quote, meta_json, first_seen, last_seen
         FROM relations WHERE src=?1 OR dst=?1",
    )?;
    let rels = rel_stmt
        .query_map([alias_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(rel_stmt);

    tx.execute("DELETE FROM relations WHERE src=?1 OR dst=?1", [alias_id])?;
    let mut relations_rewritten = 0u64;
    let mut self_loops_dropped = 0u64;
    for (src, dst, rel, weight, conf, ev_art, ev_quote, meta_json, first_seen, last_seen) in rels {
        let new_src = if src == alias_id {
            resolved_canonical.clone()
        } else {
            src
        };
        let new_dst = if dst == alias_id {
            resolved_canonical.clone()
        } else {
            dst
        };
        if new_src == new_dst {
            self_loops_dropped += 1;
            continue;
        }
        upsert_relation_tx(
            tx,
            &RelationInput {
                src: new_src.clone(),
                dst: new_dst.clone(),
                rel: rel.clone(),
                weight,
                confidence: RelationConfidence::parse(&conf),
                evidence_artifact: ev_art,
                evidence_quote: ev_quote,
                meta_json,
                observed_at: last_seen,
            },
        )?;
        if !first_seen.is_empty() {
            tx.execute(
                "UPDATE relations
                 SET first_seen = CASE
                   WHEN first_seen = '' OR ?1 < first_seen THEN ?1
                   ELSE first_seen
                 END
                 WHERE src = ?2 AND dst = ?3 AND rel = ?4",
                params![first_seen, new_src, new_dst, rel],
            )?;
        }
        relations_rewritten += 1;
    }

    // 3. Rewrite foreign entity_id references on artifacts/chunks/events/claims/views.
    let artifacts_updated = tx.execute(
        "UPDATE artifacts SET entity_id=?1 WHERE entity_id=?2",
        params![resolved_canonical, alias_id],
    )? as u64;
    let chunks_updated = tx.execute(
        "UPDATE chunks SET entity_id=?1 WHERE entity_id=?2",
        params![resolved_canonical, alias_id],
    )? as u64;
    let events_updated = tx.execute(
        "UPDATE events SET entity_id=?1 WHERE entity_id=?2",
        params![resolved_canonical, alias_id],
    )? as u64;
    let claims_updated = tx.execute(
        "UPDATE claims SET entity_id=?1 WHERE entity_id=?2",
        params![resolved_canonical, alias_id],
    )? as u64;
    let views_updated = tx.execute(
        "UPDATE views SET entity_id=?1 WHERE entity_id=?2",
        params![resolved_canonical, alias_id],
    )? as u64;

    // 4. Migrate entity / relation human_overrides referencing alias_id without PK collisions.
    let overrides_updated = migrate_overrides_for_merge(tx, alias_id, &resolved_canonical)?;

    // 5. Record merge lineage and remove redundant alias entity row.
    tx.execute(
        "INSERT OR REPLACE INTO entity_merges(alias_id, canonical_id, reason, confidence, evidence_artifact, updated_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            alias_id,
            resolved_canonical,
            reason,
            confidence.as_str(),
            evidence_artifact,
            effective_ts
        ],
    )?;
    tx.execute(
        "UPDATE entity_merges SET canonical_id=?1 WHERE canonical_id=?2",
        params![resolved_canonical, alias_id],
    )?;
    tx.execute("DELETE FROM entities WHERE id=?1", [alias_id])?;
    Ok(EntityMergeReport {
        merged: true,
        dry_run: false,
        alias_id: alias_id.to_owned(),
        canonical_id: resolved_canonical,
        aliases_added,
        artifacts_updated,
        chunks_updated,
        events_updated,
        claims_updated,
        views_updated,
        relations_rewritten,
        self_loops_dropped,
        overrides_updated,
    })
}

fn migrate_overrides_for_merge(
    tx: &rusqlite::Transaction<'_>,
    alias_id: &str,
    canonical_id: &str,
) -> Result<u64, StoreError> {
    let mut updated = 0u64;
    let entity_keys = [format!("entity:{alias_id}"), alias_id.to_owned()];
    for old_key in entity_keys {
        let new_key = format!("entity:{canonical_id}");
        let row: Option<(String, String, Option<String>, i64, String, String)> = tx
            .query_row(
                "SELECT target_kind, verdict, override_lifecycle, pin_canonical, note, updated_at
                 FROM human_overrides WHERE target_key=?1",
                [&old_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        if let Some((tk, v, lc, pin, note, ts)) = row {
            tx.execute("DELETE FROM human_overrides WHERE target_key=?1", [&old_key])?;
            let changed = tx.execute(
                "INSERT OR IGNORE INTO human_overrides(target_key, target_kind, verdict, override_lifecycle, pin_canonical, note, updated_at)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![new_key, tk, v, lc, pin, note, ts],
            )?;
            if changed > 0 {
                updated += 1;
            }
        }
    }

    let mut rel_stmt = tx.prepare(
        "SELECT target_key, target_kind, verdict, override_lifecycle, pin_canonical, note, updated_at
         FROM human_overrides WHERE target_key LIKE 'rel:%'",
    )?;
    let rel_rows = rel_stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(rel_stmt);

    for (old_key, tk, v, lc, pin, note, ts) in rel_rows {
        let Some(rest) = old_key.strip_prefix("rel:") else {
            continue;
        };
        let parts: Vec<&str> = rest.split('|').collect();
        if parts.len() != 3 {
            continue;
        }
        if parts[0] != alias_id && parts[2] != alias_id {
            continue;
        }
        tx.execute("DELETE FROM human_overrides WHERE target_key=?1", [&old_key])?;
        let new_src = if parts[0] == alias_id {
            canonical_id
        } else {
            parts[0]
        };
        let new_dst = if parts[2] == alias_id {
            canonical_id
        } else {
            parts[2]
        };
        if new_src == new_dst {
            continue;
        }
        let new_key = format!("rel:{new_src}|{}|{new_dst}", parts[1]);
        let changed = tx.execute(
            "INSERT OR IGNORE INTO human_overrides(target_key, target_kind, verdict, override_lifecycle, pin_canonical, note, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![new_key, tk, v, lc, pin, note, ts],
        )?;
        if changed > 0 {
            updated += 1;
        }
    }
    Ok(updated)
}

fn compatible_merge_kinds(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    matches!(
        (a, b),
        (
            "project" | "program" | "workstream",
            "project" | "program" | "workstream"
        )
    )
}

pub(crate) fn is_private_domain(domain: &str) -> bool {
    policy_is_private_domain(domain)
}

fn load_entity_merges_map(conn: &Connection) -> Result<HashMap<String, String>, StoreError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='entity_merges')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(HashMap::new());
    }
    let mut stmt = conn.prepare("SELECT alias_id, canonical_id FROM entity_merges")?;
    let mut out = HashMap::new();
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (a, c) = row?;
        out.insert(a, c);
    }
    Ok(out)
}

fn follow_merge_map<'a>(merges: &'a HashMap<String, String>, id: &'a str) -> &'a str {
    let mut cur = id;
    for _ in 0..8 {
        match merges.get(cur) {
            Some(next) if next != cur => cur = next.as_str(),
            _ => break,
        }
    }
    cur
}

/// True when a generic term is the entity's own identity (in its id slug or as a word of its name),
/// e.g. `Compliance` on `ent:proj:compliance-cra`. That alias routes nothing new and pollutes no
/// other project, so warning on (or cleaning) it every build is noise.
fn alias_names_entity_itself(id: &str, name: &str, norm_alias: &str) -> bool {
    let words = |text: &str| -> String {
        let spaced: String = text
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
            .collect();
        format!(
            " {} ",
            spaced.split_whitespace().collect::<Vec<_>>().join(" ")
        )
    };
    let needle = words(norm_alias);
    if needle.trim().is_empty() {
        return false;
    }
    let slug = entity_tail_slug(id).unwrap_or(id);
    words(slug).contains(&needle) || words(name).contains(&needle)
}

/// Inspects `entities` for generic technical aliases attached to customer/org/project entities.
pub fn detect_generic_aliases(pool: &ReadPool) -> Result<Vec<AliasWarning>, StoreError> {
    pool.with_connection(detect_generic_aliases_conn)
}

fn detect_generic_aliases_conn(conn: &Connection) -> Result<Vec<AliasWarning>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, kind, aliases_json FROM entities
         WHERE kind IN ('org','program','project','workstream')",
    )?;
    let mut warnings = Vec::new();
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    for row in rows {
        let (id, name, kind, aliases_json) = row?;
        let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
        for alias in aliases {
            let norm = alias.trim().to_ascii_lowercase();
            if GENERIC_ALIAS_TERMS.contains(&norm.as_str())
                && !alias_names_entity_itself(&id, &name, &norm)
            {
                warnings.push(AliasWarning {
                    entity_id: id.clone(),
                    entity_name: name.clone(),
                    entity_kind: kind.clone(),
                    generic_alias: alias,
                });
            }
        }
    }
    warnings.sort_by(|a, b| {
        a.entity_id
            .cmp(&b.entity_id)
            .then_with(|| a.generic_alias.cmp(&b.generic_alias))
    });
    Ok(warnings)
}

/// Returns a single-entity card with outgoing/incoming relations, recent docs, active claims, and events.
pub fn entity_card(
    pool: &ReadPool,
    scope: AccessScope,
    id_or_query: &str,
    limit: u32,
    include_inferred: bool,
) -> Result<Option<EntityCard>, StoreError> {
    entity_card_with_policy(
        pool,
        scope,
        &ScopePolicy::default(),
        id_or_query,
        limit,
        include_inferred,
    )
}

/// Policy-aware single-entity card query.
pub fn entity_card_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    id_or_query: &str,
    limit: u32,
    include_inferred: bool,
) -> Result<Option<EntityCard>, StoreError> {
    let conn = pool.connection()?;
    let Some(entity) = resolve_entity(&conn, scope, policy, id_or_query)? else {
        return Ok(None);
    };
    let cap = limit.clamp(1, 100) as usize;
    let all_edges = load_scoped_edges(
        &conn,
        scope,
        policy,
        Some(&entity.id),
        None,
        include_inferred,
        false,
    )?;
    let mut outgoing = Vec::new();
    let mut incoming = Vec::new();
    for edge in all_edges {
        if edge.src == entity.id {
            if outgoing.len() < cap {
                outgoing.push(edge);
            }
        } else if edge.dst == entity.id && incoming.len() < cap {
            incoming.push(edge);
        }
    }

    let doc_f = artifact_filter_with_policy(policy, scope, "a");
    let (docs_sql, docs_params) = if entity.kind == "person" {
        let mut p = Vec::with_capacity(doc_f.params.len() + 2);
        p.push(SqlValue::Text(entity.id.clone()));
        p.push(SqlValue::Text(entity.id.clone()));
        p.extend(doc_f.params);
        (
            format!(
                "SELECT DISTINCT a.id,a.title,a.kind,a.domain,a.uri,{} FROM artifacts a
                 JOIN relations r ON ((r.src=a.id AND r.dst=? AND r.rel='authored_by')
                                   OR (r.dst=a.id AND r.src=? AND r.rel='collaborates_on'))
                 WHERE {} ORDER BY a.mtime DESC LIMIT 8",
                version_sql("a"),
                doc_f.sql
            ),
            p,
        )
    } else {
        let mut p = Vec::with_capacity(doc_f.params.len() + 1);
        p.push(SqlValue::Text(entity.id.clone()));
        p.extend(doc_f.params);
        (
            format!(
                "SELECT a.id,a.title,a.kind,a.domain,a.uri,{} FROM artifacts a
                 WHERE a.entity_id=? AND {} ORDER BY a.mtime DESC LIMIT 8",
                version_sql("a"),
                doc_f.sql
            ),
            p,
        )
    };
    let docs = conn
        .prepare(&docs_sql)?
        .query_map(params_from_iter(docs_params), |r| {
            Ok(serde_json::json!({
                "artifact_id": r.get::<_, String>(0)?,
                "title": r.get::<_, String>(1)?,
                "kind": r.get::<_, String>(2)?,
                "domain": r.get::<_, String>(3)?,
                "uri": r.get::<_, String>(4)?,
                "version": r.get::<_, String>(5)?
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let claim_rows = claims_with_policy(pool, scope, policy, Some(&entity.id), None, 8)
        .map_err(|e| StoreError::Invalid(e.to_string()))?;
    let claims_json = claim_rows
        .into_iter()
        .map(|c| {
            serde_json::json!({
                "id": c.id,
                "topic": c.topic,
                "text": c.text,
                "status": c.status,
                "doc_date": c.doc_date,
                "source_artifact": c.source_artifact,
                "source_version": c.source_version
            })
        })
        .collect();

    let ev_f = event_filter_with_policy(policy, scope, "ev", false);
    let mut ev_params = Vec::with_capacity(ev_f.params.len() + 1);
    ev_params.push(SqlValue::Text(entity.id.clone()));
    ev_params.extend(ev_f.params);
    let events = conn
        .prepare(&format!(
            "SELECT ev.id,ev.kind,ev.ts,ev.summary,ev.artifact_id,ev.source_version
             FROM events ev WHERE ev.entity_id=? AND {}
             ORDER BY ev.ts DESC LIMIT 8",
            ev_f.sql
        ))?
        .query_map(params_from_iter(ev_params), |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, i64>(0)?,
                "kind": r.get::<_, String>(1)?,
                "ts": r.get::<_, String>(2)?,
                "summary": r.get::<_, String>(3)?,
                "artifact_id": r.get::<_, Option<String>>(4)?,
                "source_version": r.get::<_, Option<String>>(5)?
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let (work_profile, staffing, project_staffing) = if entity.kind == "person" {
        let enrich = crate::staffing::WorkPeopleEnrichmentIndex::load(&conn, None)?;
        (
            enrich.work_profile(&entity.id, &entity.name, &entity.aliases),
            enrich.staffing(&entity.id, &entity.name, &entity.aliases),
            None,
        )
    } else if entity.kind == "project" {
        let pctx = crate::staffing::load_project_staffing_context(
            &conn,
            Some(&entity.id),
            &entity.name,
            None,
        )?;
        (None, None, pctx)
    } else {
        (None, None, None)
    };

    Ok(Some(EntityCard {
        entity,
        outgoing,
        incoming,
        docs,
        claims: claims_json,
        events,
        work_profile,
        staffing,
        project_staffing,
    }))
}

#[derive(Debug, Clone)]
pub struct GraphQuery<'a> {
    pub start: &'a str,
    pub target: Option<&'a str>,
    pub depth: u8,
    pub rel_filter: Option<&'a [String]>,
    pub include_inferred: bool,
    pub limit: u32,
}

impl<'a> GraphQuery<'a> {
    pub fn new(start: &'a str) -> Self {
        Self {
            start,
            target: None,
            depth: 1,
            rel_filter: None,
            include_inferred: true,
            limit: 40,
        }
    }
}

/// Queries a 1-to-2 hop ontology neighborhood around `query.start`, or shortest paths to `query.target`.
pub fn graph_view(
    pool: &ReadPool,
    scope: AccessScope,
    query: &GraphQuery<'_>,
) -> Result<GraphView, StoreError> {
    graph_view_with_policy(pool, scope, &ScopePolicy::default(), query)
}

/// Policy-aware ontology neighborhood / shortest-path query.
pub fn graph_view_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    query: &GraphQuery<'_>,
) -> Result<GraphView, StoreError> {
    let conn = pool.connection()?;
    let Some(center_ent) = resolve_entity(&conn, scope, policy, query.start)? else {
        return Ok(GraphView {
            center: None,
            target: None,
            nodes: vec![],
            edges: vec![],
            paths: vec![],
        });
    };
    let target_ent = match query.target {
        Some(t) if !t.trim().is_empty() => resolve_entity(&conn, scope, policy, t)?,
        _ => None,
    };

    let include_doc_housekeeping = query.rel_filter.is_some_and(|list| {
        list.iter()
            .any(|r| DEFAULT_HIDDEN_DOC_RELS.contains(&r.as_str()))
    });
    let all_edges = load_scoped_edges(
        &conn,
        scope,
        policy,
        None,
        query.rel_filter,
        query.include_inferred,
        include_doc_housekeeping,
    )?;

    let mut adj: HashMap<String, Vec<&EdgeView>> = HashMap::new();
    for e in &all_edges {
        adj.entry(e.src.clone()).or_default().push(e);
        adj.entry(e.dst.clone()).or_default().push(e);
    }

    let max_depth = query.depth.clamp(1, 2) as usize;
    let edge_cap = query.limit.clamp(1, 120) as usize;
    let mut visited_nodes: BTreeSet<String> = BTreeSet::new();
    visited_nodes.insert(center_ent.id.clone());
    let mut frontier: VecDeque<(String, usize)> = VecDeque::new();
    frontier.push_back((center_ent.id.clone(), 0));
    let mut picked_edges: Vec<GraphEdge> = Vec::new();
    let mut seen_edge_keys: HashSet<(String, String, String)> = HashSet::new();

    while let Some((curr, dist)) = frontier.pop_front() {
        if dist >= max_depth || picked_edges.len() >= edge_cap {
            continue;
        }
        if let Some(neighbors) = adj.get(&curr) {
            for e in neighbors {
                if picked_edges.len() >= edge_cap {
                    break;
                }
                let key = (e.src.clone(), e.dst.clone(), e.rel.clone());
                if seen_edge_keys.insert(key) {
                    picked_edges.push(GraphEdge {
                        src: e.src.clone(),
                        dst: e.dst.clone(),
                        rel: e.rel.clone(),
                        weight: e.weight,
                        confidence: e.confidence.clone(),
                        evidence_artifact: e.evidence_artifact.clone(),
                        evidence_quote: e.evidence_quote.clone(),
                        last_seen: e.last_seen.clone(),
                    });
                }
                let next = if e.src == curr { &e.dst } else { &e.src };
                if visited_nodes.insert(next.clone()) {
                    frontier.push_back((next.clone(), dist + 1));
                }
            }
        }
    }

    let paths = if let Some(ref tgt) = target_ent {
        let found = find_shortest_paths(&center_ent.id, &tgt.id, &adj, 3, 3);
        for p in &found {
            for nid in &p.nodes {
                visited_nodes.insert(nid.clone());
            }
            for e in &p.edges {
                let key = (e.src.clone(), e.dst.clone(), e.rel.clone());
                if seen_edge_keys.insert(key) {
                    picked_edges.push(e.clone());
                }
            }
        }
        found
    } else {
        vec![]
    };

    let nodes = load_graph_nodes(&conn, scope, policy, &visited_nodes)?;
    Ok(GraphView {
        center: Some(GraphNode {
            id: center_ent.id,
            kind: center_ent.kind,
            domain: center_ent.domain,
            name: center_ent.name,
            summary: center_ent.summary,
        }),
        target: target_ent.map(|t| GraphNode {
            id: t.id,
            kind: t.kind,
            domain: t.domain,
            name: t.name,
            summary: t.summary,
        }),
        nodes,
        edges: picked_edges,
        paths,
    })
}

/// Returns scoped people entities enriched with orgs (`belongs_to`), projects (`participates_in`),
/// and top interaction peers (`interacts_with`).
pub fn people_directory(
    pool: &ReadPool,
    scope: AccessScope,
    query: Option<&str>,
    limit: u32,
) -> Result<Vec<PersonSummary>, StoreError> {
    people_directory_with_policy(pool, scope, &ScopePolicy::default(), query, limit)
}

/// Policy-aware people directory query.
pub fn people_directory_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    query: Option<&str>,
    limit: u32,
) -> Result<Vec<PersonSummary>, StoreError> {
    people_directory_filtered_with_policy(
        pool,
        scope,
        policy,
        &crate::staffing::PeopleDirectoryFilter {
            query,
            limit,
            ..Default::default()
        },
    )
}

/// Policy-aware people directory query with work-roster & staffing enrichment and structured
/// filters (`status`: `idle|overloaded|on_leave|active|offboarded`, `tag`, `project`, `org`).
pub fn people_directory_filtered_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    filter: &crate::staffing::PeopleDirectoryFilter<'_>,
) -> Result<Vec<PersonSummary>, StoreError> {
    let conn = pool.connection()?;
    let ent_f = policy.sql_filter(scope, ScopeTable::Entities, "e");
    let ent_summary = entity_summary_sql("e");
    let ent_noise = entity_noise_sql("e");
    let mut stmt = conn.prepare(&format!(
        "SELECT e.id, e.domain, e.name, {ent_summary}, e.aliases_json
         FROM entities e
         WHERE e.kind = 'person' AND {} AND NOT {ent_noise}
         ORDER BY e.name ASC",
        ent_f.sql
    ))?;
    let q_lower = filter
        .query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    let status_filter = filter
        .status
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let tag_filter = filter
        .tag
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let project_filter = filter
        .project
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let org_filter = filter
        .org
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let people = stmt
        .query_map(params_from_iter(ent_f.params), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let enrich = crate::staffing::WorkPeopleEnrichmentIndex::load(&conn, filter.today)?;
    let edges = load_scoped_edges(&conn, scope, policy, None, None, true, false)?;
    let mut out = Vec::new();
    for (id, domain, name, summary, aliases_json) in people {
        let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
        let work_profile = enrich.work_profile(&id, &name, &aliases);
        let staffing = enrich.staffing(&id, &name, &aliases);

        if let Some(ref q) = q_lower {
            let matched = name.to_lowercase().contains(q)
                || id.to_lowercase().contains(q)
                || aliases.iter().any(|a| a.to_lowercase().contains(q))
                || work_profile.as_ref().is_some_and(|wp| {
                    wp.role_title.to_lowercase().contains(q)
                        || wp.dept.to_lowercase().contains(q)
                        || wp.tags.iter().any(|t| t.to_lowercase().contains(q))
                });
            if !matched {
                continue;
            }
        }
        let mut orgs = BTreeSet::new();
        let mut projects = BTreeSet::new();
        if let Some(ref wp) = work_profile {
            if !wp.org.is_empty() {
                orgs.insert(wp.org.clone());
            }
            if !wp.dept.is_empty() {
                orgs.insert(wp.dept.clone());
            }
            for pr in &wp.project_roles {
                projects.insert(pr.project.clone());
            }
        }
        if let Some(ref st) = staffing {
            for w in &st.weeks {
                for slot in &w.slots {
                    projects.insert(slot.project.clone());
                }
            }
        }
        let mut peers: Vec<(f64, String)> = Vec::new();
        for e in &edges {
            if e.src == id && e.rel == "belongs_to" && e.peer_kind == "org" {
                orgs.insert(e.peer_name.clone());
            } else if e.src == id
                && matches!(
                    e.rel.as_str(),
                    "participates_in" | "role_in" | "collaborates_on" | "owns_project"
                )
                && matches!(
                    e.peer_kind.as_str(),
                    "project" | "workstream" | "program" | "repo" | "org"
                )
            {
                projects.insert(e.peer_name.clone());
            } else if e.rel == "interacts_with" && (e.src == id || e.dst == id) {
                let peer_name = if e.src == id {
                    e.peer_name.clone()
                } else {
                    lookup_entity_name(&conn, &e.src).unwrap_or_else(|| e.src.clone())
                };
                peers.push((e.weight, peer_name));
            }
        }

        // Apply structured filters (status / tag / project / org).
        if let Some(ref sf) = status_filter {
            let ok = match sf.as_str() {
                "idle" => staffing.as_ref().is_some_and(|s| s.idle),
                "overloaded" => staffing
                    .as_ref()
                    .is_some_and(|s| s.overloaded || s.overloaded_any_week),
                "on_leave" => {
                    staffing.as_ref().is_some_and(|s| s.on_leave)
                        || work_profile
                            .as_ref()
                            .is_some_and(|wp| wp.employment_status == "on_leave")
                }
                "active" => work_profile
                    .as_ref()
                    .is_some_and(|wp| wp.employment_status == "active"),
                "offboarded" => work_profile
                    .as_ref()
                    .is_some_and(|wp| wp.employment_status == "offboarded"),
                _ => false,
            };
            if !ok {
                continue;
            }
        }
        if let Some(ref tf) = tag_filter {
            let ok = work_profile
                .as_ref()
                .is_some_and(|wp| wp.tags.iter().any(|t| t.to_lowercase().contains(tf)));
            if !ok {
                continue;
            }
        }
        if let Some(ref pf) = project_filter {
            let ok = projects.iter().any(|p| p.to_lowercase().contains(pf))
                || staffing.as_ref().is_some_and(|st| {
                    st.weeks.iter().any(|w| {
                        w.slots.iter().any(|slot| {
                            slot.project.to_lowercase().contains(pf)
                                || slot
                                    .project_entity_id
                                    .as_deref()
                                    .is_some_and(|eid| eid.to_lowercase().contains(pf))
                        })
                    })
                });
            if !ok {
                continue;
            }
        }
        if let Some(ref of) = org_filter {
            let ok = orgs.iter().any(|o| o.to_lowercase().contains(of));
            if !ok {
                continue;
            }
        }

        peers.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });
        let mut top_peers = Vec::new();
        for (_, pname) in peers {
            if !top_peers.contains(&pname) {
                top_peers.push(pname);
                if top_peers.len() >= 4 {
                    break;
                }
            }
        }
        let doc_f = artifact_filter_with_policy(policy, scope, "a");
        let mut doc_params = Vec::with_capacity(doc_f.params.len() + 2);
        doc_params.push(SqlValue::Text(id.clone()));
        doc_params.push(SqlValue::Text(id.clone()));
        doc_params.extend(doc_f.params);
        let doc_count: i64 = conn.query_row(
            &format!(
                "SELECT count(DISTINCT a.id) FROM artifacts a
                 JOIN relations r ON ((r.src=a.id AND r.dst=? AND r.rel='authored_by')
                                   OR (r.dst=a.id AND r.src=? AND r.rel='collaborates_on'))
                 WHERE {}",
                doc_f.sql
            ),
            params_from_iter(doc_params),
            |r| r.get(0),
        )?;
        out.push(PersonSummary {
            id,
            name,
            domain,
            summary,
            aliases,
            orgs: orgs.into_iter().collect(),
            projects: projects.into_iter().collect(),
            top_peers,
            doc_count: doc_count.max(0) as u64,
            work_profile,
            staffing,
        });
    }
    out.sort_by(|a, b| {
        let score = |p: &PersonSummary| {
            let roster_bonus = u64::from(p.work_profile.is_some()) * 4
                + u64::from(p.staffing.is_some()) * 6;
            (p.projects.len() * 3 + p.orgs.len() * 2 + p.top_peers.len()) as u64
                + p.doc_count
                + roster_bonus
        };
        score(b).cmp(&score(a)).then_with(|| a.name.cmp(&b.name))
    });
    let cap = if filter.limit == 0 {
        30
    } else {
        filter.limit.clamp(1, 100)
    };
    out.truncate(cap as usize);
    Ok(out)
}

fn find_shortest_paths(
    start: &str,
    target: &str,
    adj: &HashMap<String, Vec<&EdgeView>>,
    max_hops: usize,
    max_paths: usize,
) -> Vec<GraphPath> {
    if start == target {
        return vec![];
    }
    let mut results = Vec::new();
    let mut queue: VecDeque<(String, Vec<String>, Vec<GraphEdge>)> = VecDeque::new();
    queue.push_back((start.to_owned(), vec![start.to_owned()], vec![]));
    let mut best_len: Option<usize> = None;

    while let Some((curr, nodes, edges)) = queue.pop_front() {
        if let Some(best) = best_len
            && edges.len() > best
        {
            break;
        }
        if edges.len() >= max_hops {
            continue;
        }
        let Some(neighbors) = adj.get(&curr) else {
            continue;
        };
        for e in neighbors {
            let next = if e.src == curr { &e.dst } else { &e.src };
            if nodes.iter().any(|n| n == next) {
                continue;
            }
            // Per DESIGN §读4.4: paths do not transit through the owner hub node.
            if next != target && next == "ent:person:owner" {
                continue;
            }
            let mut next_nodes = nodes.clone();
            next_nodes.push(next.clone());
            let mut next_edges = edges.clone();
            next_edges.push(GraphEdge {
                src: e.src.clone(),
                dst: e.dst.clone(),
                rel: e.rel.clone(),
                weight: e.weight,
                confidence: e.confidence.clone(),
                evidence_artifact: e.evidence_artifact.clone(),
                evidence_quote: e.evidence_quote.clone(),
                last_seen: e.last_seen.clone(),
            });
            if next == target {
                best_len.get_or_insert(next_edges.len());
                let conf = next_edges
                    .iter()
                    .map(|h| RelationConfidence::parse(&h.confidence))
                    .fold(RelationConfidence::Curated, RelationConfidence::weakest);
                results.push(GraphPath {
                    hops: next_edges.len(),
                    confidence: conf.as_str().into(),
                    nodes: next_nodes,
                    edges: next_edges,
                });
                if results.len() >= max_paths {
                    return results;
                }
            } else {
                queue.push_back((next.clone(), next_nodes, next_edges));
            }
        }
    }
    results
}

fn resolve_entity(
    conn: &Connection,
    scope: AccessScope,
    policy: &ScopePolicy,
    id_or_query: &str,
) -> Result<Option<Entity>, StoreError> {
    let q = id_or_query.trim();
    if q.is_empty() {
        return Ok(None);
    }
    let ent_f = policy.sql_filter(scope, ScopeTable::Entities, "e");
    let summary_sql = entity_summary_sql("e");
    // 1. Exact ID match (including merged alias IDs when entity_merges exists).
    let merges = load_entity_merges_map(conn)?;
    let target_id = follow_merge_map(&merges, q);
    let mut exact_params = Vec::with_capacity(ent_f.params.len() + 1);
    exact_params.push(SqlValue::Text(target_id.to_owned()));
    exact_params.extend(ent_f.params.clone());
    if let Some(ent) = conn
        .query_row(
            &format!(
                "SELECT e.id,e.kind,e.domain,e.name,{summary_sql},e.aliases_json
                 FROM entities e WHERE e.id=? AND {}",
                ent_f.sql
            ),
            params_from_iter(exact_params),
            row_to_entity,
        )
        .optional()?
    {
        return Ok(Some(ent));
    }
    // 2. Name or alias lookup (exact > alias > substring)
    let ql = q.to_lowercase();
    let mut stmt = conn.prepare(&format!(
        "SELECT e.id,e.kind,e.domain,e.name,{summary_sql},e.aliases_json
         FROM entities e WHERE {}",
        ent_f.sql
    ))?;
    let all = stmt
        .query_map(params_from_iter(ent_f.params), row_to_entity)?
        .collect::<Result<Vec<_>, _>>()?;
    let mut best: Option<(u8, Entity)> = None;
    for ent in all {
        let rank = if ent.name.to_lowercase() == ql {
            Some(0)
        } else if ent.aliases.iter().any(|a| a.to_lowercase() == ql) {
            Some(1)
        } else if ent.id.to_lowercase().ends_with(&format!(":{ql}")) {
            Some(2)
        } else if ent.name.to_lowercase().contains(&ql)
            || ent.aliases.iter().any(|a| a.to_lowercase().contains(&ql))
        {
            Some(3)
        } else {
            None
        };
        if let Some(r) = rank
            && best.as_ref().is_none_or(|(br, _)| r < *br)
        {
            best = Some((r, ent));
            if r == 0 {
                break;
            }
        }
    }
    Ok(best.map(|(_, e)| e))
}

fn row_to_entity(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entity> {
    let aliases_json: String = r.get(5)?;
    let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
    Ok(Entity {
        id: r.get(0)?,
        kind: r.get(1)?,
        domain: r.get(2)?,
        name: r.get(3)?,
        summary: r.get(4)?,
        aliases,
    })
}

fn load_scoped_edges(
    conn: &Connection,
    scope: AccessScope,
    policy: &ScopePolicy,
    center_id: Option<&str>,
    rel_filter: Option<&[String]>,
    include_inferred: bool,
    include_doc_housekeeping: bool,
) -> Result<Vec<EdgeView>, StoreError> {
    let s_f = policy.sql_filter(scope, ScopeTable::Entities, "es");
    let d_f = policy.sql_filter(scope, ScopeTable::Entities, "ed");
    let art_f = policy.sql_filter(scope, ScopeTable::Artifacts, "a");
    let art_noise = noise_sql("a");
    let has_v3_cols: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('relations') WHERE name='confidence')",
        [],
        |r| r.get(0),
    )?;
    let mut sql_params = Vec::with_capacity(
        s_f.params.len() + d_f.params.len() + art_f.params.len() + 2,
    );
    sql_params.extend(s_f.params);
    sql_params.extend(d_f.params);
    let (conf_expr, ev_art_expr, ev_quote_expr, last_seen_expr, meta_expr, ev_filter_sql) =
        if has_v3_cols {
            sql_params.extend(art_f.params);
            (
                "r.confidence",
                "r.evidence_artifact",
                "r.evidence_quote",
                "r.last_seen",
                "r.meta_json",
                format!(
                    "AND (
                       r.evidence_artifact IS NULL OR r.evidence_artifact = ''
                       OR EXISTS(SELECT 1 FROM artifacts a WHERE a.id=r.evidence_artifact AND {} AND NOT {art_noise})
                     )",
                    art_f.sql
                ),
            )
        } else {
            ("'observed'", "NULL", "''", "''", "'{}'", String::new())
        };
    let private_rel_filter = match scope {
        AccessScope::Owner => String::new(),
        AccessScope::NonSensitive | AccessScope::WorkOnly => format!(
            "AND lower(r.rel) != 'family_of'
             AND NOT (
               (json_valid({meta_expr}) AND (
                 lower(COALESCE(json_extract({meta_expr}, '$.visibility'), '')) = 'private_self'
                 OR COALESCE(json_extract({meta_expr}, '$.private'), 0) = 1
               ))
               OR (NOT json_valid({meta_expr}) AND lower({meta_expr}) LIKE '%private_self%')
             )"
        ),
    };
    let mut sql = format!(
        "SELECT r.src, r.dst, r.rel, r.weight,
                CASE
                  WHEN {conf_expr} = 'curated' THEN 'curated'
                  WHEN EXISTS(SELECT 1 FROM human_overrides h WHERE h.target_key='rel:'||r.src||'|'||r.rel||'|'||r.dst AND h.verdict='confirm')
                  THEN 'confirmed'
                  ELSE {conf_expr}
                END AS eff_conf,
                {ev_art_expr}, {ev_quote_expr}, {last_seen_expr},
                es.name, es.kind, es.domain,
                ed.name, ed.kind, ed.domain,
                {meta_expr}
         FROM relations r
         JOIN entities es ON es.id = r.src AND {}
         JOIN entities ed ON ed.id = r.dst AND {}
         WHERE NOT EXISTS(
           SELECT 1 FROM human_overrides h
           WHERE h.target_key='rel:'||r.src||'|'||r.rel||'|'||r.dst AND h.verdict='noise'
         )
         {private_rel_filter}
         {ev_filter_sql}",
        s_f.sql, d_f.sql
    );
    if !include_inferred {
        sql.push_str(" AND eff_conf IN ('observed','confirmed','curated')");
    }
    if let Some(cid) = center_id {
        sql.push_str(" AND (r.src = ? OR r.dst = ?)");
        sql_params.push(SqlValue::Text(cid.to_owned()));
        sql_params.push(SqlValue::Text(cid.to_owned()));
    }
    sql.push_str(" ORDER BY CASE eff_conf WHEN 'curated' THEN 0 WHEN 'confirmed' THEN 1 WHEN 'observed' THEN 2 ELSE 3 END, r.weight DESC, 8 DESC");

    let mut stmt = conn.prepare(&sql)?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<(EdgeView, String, String, String)> {
        let src: String = r.get(0)?;
        let dst: String = r.get(1)?;
        let src_dom: String = r.get(10)?;
        let dst_dom: String = r.get(13)?;
        let meta_json: String = r.get(14)?;
        let is_out = center_id.is_none_or(|c| c == src);
        let (peer_id, peer_name, peer_kind, peer_domain, direction) = if is_out {
            (dst.clone(), r.get(11)?, r.get(12)?, dst_dom.clone(), "out")
        } else {
            (src.clone(), r.get(8)?, r.get(9)?, src_dom.clone(), "in")
        };
        Ok((
            EdgeView {
                direction: direction.into(),
                src,
                dst,
                peer_id,
                peer_name,
                peer_kind,
                peer_domain,
                rel: r.get(2)?,
                weight: r.get(3)?,
                confidence: r.get(4)?,
                evidence_artifact: r.get(5)?,
                evidence_quote: r.get(6)?,
                last_seen: r.get(7)?,
            },
            meta_json,
            src_dom,
            dst_dom,
        ))
    };

    let rows: Vec<(EdgeView, String, String, String)> = stmt
        .query_map(params_from_iter(sql_params), map_row)?
        .collect::<Result<Vec<_>, _>>()?;

    let filtered = rows
        .into_iter()
        .filter(|(e, meta_json, src_dom, dst_dom)| {
            if !policy.allows_relation(scope, &e.rel, meta_json, &e.src, &e.dst, src_dom, dst_dom) {
                return false;
            }
            if let Some(allowed) = rel_filter {
                allowed.iter().any(|r| r == &e.rel)
            } else if include_doc_housekeeping {
                true
            } else {
                !DEFAULT_HIDDEN_DOC_RELS.contains(&e.rel.as_str())
            }
        })
        .map(|(e, ..)| e)
        .collect();
    Ok(filtered)
}

fn load_graph_nodes(
    conn: &Connection,
    scope: AccessScope,
    policy: &ScopePolicy,
    ids: &BTreeSet<String>,
) -> Result<Vec<GraphNode>, StoreError> {
    let mut out = Vec::new();
    let ent_f = policy.sql_filter(scope, ScopeTable::Entities, "e");
    let summary_sql = entity_summary_sql("e");
    let mut stmt = conn.prepare(&format!(
        "SELECT e.id,e.kind,e.domain,e.name,{summary_sql} FROM entities e WHERE e.id=? AND {}",
        ent_f.sql
    ))?;
    for id in ids {
        let mut p = Vec::with_capacity(ent_f.params.len() + 1);
        p.push(SqlValue::Text(id.clone()));
        p.extend(ent_f.params.clone());
        if let Some(node) = stmt
            .query_row(params_from_iter(p), |r| {
                Ok(GraphNode {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    domain: r.get(2)?,
                    name: r.get(3)?,
                    summary: r.get(4)?,
                })
            })
            .optional()?
        {
            out.push(node);
        }
    }
    Ok(out)
}

fn lookup_entity_name(conn: &Connection, id: &str) -> Option<String> {
    conn.query_row("SELECT name FROM entities WHERE id=?1", [id], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
}

fn count_by_column(
    conn: &Connection,
    table: &str,
    column: &str,
) -> Result<BTreeMap<String, u64>, StoreError> {
    let mut out = BTreeMap::new();
    let mut stmt = conn.prepare(&format!(
        "SELECT {column}, count(*) FROM {table} GROUP BY {column}"
    ))?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    for row in rows {
        let (k, c) = row?;
        out.insert(k, c.max(0) as u64);
    }
    Ok(out)
}

// === Header & Person / Org Deterministic Extractors ===

#[derive(Default)]
struct MailHeaders {
    sender: Option<(String, Option<String>)>,
    recipients: Vec<(String, Option<String>)>,
    cc: Vec<(String, Option<String>)>,
}

impl MailHeaders {
    fn all_entries(&self) -> Vec<(String, Option<String>, f64, &'static str)> {
        let mut out = Vec::new();
        if let Some((n, e)) = &self.sender {
            out.push((n.clone(), e.clone(), 1.0, "sender"));
        }
        for (n, e) in &self.recipients {
            out.push((n.clone(), e.clone(), 0.7, "recipient"));
        }
        for (n, e) in &self.cc {
            out.push((n.clone(), e.clone(), 0.4, "cc"));
        }
        out
    }
}

fn parse_mail_headers(text: &str) -> MailHeaders {
    let mut h = MailHeaders::default();
    for line in text.lines().take(20) {
        let trimmed = line.trim().trim_start_matches('-').trim();
        if let Some(rest) = trimmed
            .strip_prefix("发件人:")
            .or_else(|| trimmed.strip_prefix("发件人："))
            .or_else(|| trimmed.strip_prefix("From:"))
        {
            h.sender = parse_address_list(rest).into_iter().next();
        } else if let Some(rest) = trimmed
            .strip_prefix("收件人:")
            .or_else(|| trimmed.strip_prefix("收件人："))
            .or_else(|| trimmed.strip_prefix("To:"))
        {
            h.recipients.extend(parse_address_list(rest));
        } else if let Some(rest) = trimmed
            .strip_prefix("抄送:")
            .or_else(|| trimmed.strip_prefix("抄送："))
            .or_else(|| trimmed.strip_prefix("Cc:"))
            .or_else(|| trimmed.strip_prefix("CC:"))
        {
            h.cc.extend(parse_address_list(rest));
        }
    }
    h
}

fn parse_chat_speakers(text: &str) -> Vec<String> {
    for line in text.lines().take(15) {
        if let Some(idx) = line.find("活跃发言人:") {
            let rest = &line[idx + "活跃发言人:".len()..];
            return parse_address_list(rest)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
        }
        if let Some(idx) = line.find("活跃发言人：") {
            let rest = &line[idx + "活跃发言人：".len()..];
            return parse_address_list(rest)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
        }
    }
    vec![]
}

fn parse_address_list(raw: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for part in raw.split(['、', ',', ';', '；']) {
        let item = part.trim();
        if item.is_empty() {
            continue;
        }
        let (name_part, email_part) =
            if let (Some(lt), Some(gt)) = (item.find('<'), item.rfind('>')) {
                if lt < gt {
                    let email = item[lt + 1..gt].trim();
                    let name = item[..lt].trim().trim_matches('"');
                    let email_opt = email.contains('@').then(|| email.to_ascii_lowercase());
                    (
                        if name.is_empty() {
                            email.split('@').next().unwrap_or("").to_owned()
                        } else {
                            name.to_owned()
                        },
                        email_opt,
                    )
                } else {
                    (item.to_owned(), None)
                }
            } else if item.contains('@') && !item.contains(' ') {
                let name = item.split('@').next().unwrap_or(item).to_owned();
                (name, Some(item.to_ascii_lowercase()))
            } else {
                (item.to_owned(), None)
            };
        let clean = name_part.split('·').next().unwrap_or(&name_part).trim();
        if !clean.is_empty() && !is_non_person(clean) {
            out.push((clean.to_owned(), email_part));
        }
    }
    out
}

fn is_non_person(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.chars().count() < 2 || trimmed.chars().count() > 48 {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    NON_PERSON_TOKENS
        .iter()
        .any(|tok| lower == *tok || lower.contains(&format!(" {tok}")) || lower.ends_with(tok))
        || NON_PERSON_SUFFIXES.iter().any(|suf| trimmed.ends_with(suf))
}

fn extract_corporate_domain(email: &str) -> Option<String> {
    let domain = email.trim().rsplit('@').next()?.trim().to_ascii_lowercase();
    if domain.is_empty() || !domain.contains('.') || PUBLIC_EMAIL_DOMAINS.contains(&domain.as_str())
    {
        return None;
    }
    Some(domain)
}

fn load_person_lookup(conn: &Connection) -> Result<HashMap<String, String>, StoreError> {
    let mut map = HashMap::new();
    // Index `ent:person:owner` first so owner aliases always win deterministically.
    let mut stmt = conn.prepare(
        "SELECT id, name, aliases_json FROM entities WHERE kind='person'
         ORDER BY CASE WHEN id='ent:person:owner' THEN 0 ELSE 1 END, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, name, aliases_json) = row?;
        for key in person_lookup_keys(&name) {
            map.entry(key).or_insert_with(|| id.clone());
        }
        let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
        for a in aliases {
            for key in person_lookup_keys(&a) {
                map.entry(key).or_insert_with(|| id.clone());
            }
        }
    }
    Ok(map)
}

pub(crate) fn person_lookup_keys(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let mut keys = Vec::new();
    if trimmed.is_empty() {
        return keys;
    }
    let mut push_unique = |k: String| {
        if k.chars().count() >= 2 && !keys.contains(&k) {
            keys.push(k);
        }
    };
    let lower = trimmed.to_lowercase();
    push_unique(lower.clone());

    // Compact form without spaces/dots/hyphens (e.g. "Size Shen" -> "sizeshen", "思泽 沈" -> "思泽沈").
    let compact: String = lower
        .chars()
        .filter(|c| c.is_alphanumeric() || (0x4E00..=0x9FFF).contains(&(*c as u32)))
        .collect();
    push_unique(compact);

    // Two-token swapped order (handles "Shen Size" <-> "Size Shen" and "思泽 沈" <-> "沈思泽").
    let tokens: Vec<&str> = lower
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | '.'))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() == 2 {
        push_unique(format!("{} {}", tokens[1], tokens[0]));
        push_unique(format!("{}{}", tokens[1], tokens[0]));
    }

    // Also index base name before parentheses and inner alias inside parentheses: "张三(San)" -> "张三", "san".
    if let Some(pos) = trimmed.find(['(', '（']) {
        let open_len = trimmed[pos..].chars().next().map_or(1, char::len_utf8);
        let base = trimmed[..pos].trim();
        if base.chars().count() >= 2 {
            push_unique(base.to_lowercase());
        }
        let after_open = &trimmed[pos + open_len..];
        if let Some(end) = after_open.find([')', '）']) {
            let inner = after_open[..end].trim();
            if inner.chars().count() >= 2 && !inner.contains('@') {
                push_unique(inner.to_lowercase());
            }
        }
    }
    keys
}

fn resolve_or_create_person(
    tx: &rusqlite::Transaction<'_>,
    merges: &HashMap<String, String>,
    index: &mut HashMap<String, String>,
    raw_name: &str,
    domain: &str,
    ts: &str,
    report: &mut OntologyReport,
) -> Result<Option<String>, StoreError> {
    let clean = raw_name.trim();
    if is_non_person(clean) {
        return Ok(None);
    }
    for key in person_lookup_keys(clean) {
        if let Some(existing) = index.get(&key) {
            return Ok(Some(existing.clone()));
        }
    }
    let slug = slugify(clean);
    if slug.is_empty() {
        return Ok(None);
    }
    let candidate_id = format!("ent:person:{slug}");
    let id = follow_merge_map(merges, &candidate_id).to_owned();
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO entities(id,kind,domain,name,summary,aliases_json,updated_at)
         VALUES(?1,'person',?2,?3,'协作者（本体骨架抽取）',?4,?5)",
        params![
            id,
            domain,
            clean,
            serde_json::json!([clean]).to_string(),
            ts
        ],
    )?;
    if inserted > 0 {
        report.entities_created += 1;
    }
    for key in person_lookup_keys(clean) {
        index.insert(key, id.clone());
    }
    Ok(Some(id))
}

fn load_org_lookup(conn: &Connection) -> Result<Vec<(String, Vec<String>)>, StoreError> {
    let mut out = Vec::new();
    let mut stmt = conn.prepare("SELECT id, name, aliases_json FROM entities WHERE kind='org'")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, name, aliases_json) = row?;
        let mut keys = vec![id.to_lowercase(), name.to_lowercase()];
        if let Some(tail) = entity_tail_slug(&id) {
            keys.push(tail.to_owned());
        }
        let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
        for a in aliases {
            keys.push(a.to_lowercase());
        }
        out.push((id, keys));
    }
    Ok(out)
}

fn resolve_or_create_org_for_domain(
    tx: &rusqlite::Transaction<'_>,
    orgs: &mut Vec<(String, Vec<String>)>,
    corp_domain: &str,
    kb_domain: &str,
    ts: &str,
    report: &mut OntologyReport,
) -> Result<Option<String>, StoreError> {
    let stem = corp_domain
        .split('.')
        .next()
        .unwrap_or(corp_domain)
        .to_ascii_lowercase();
    let stem_head = stem.split('-').next().unwrap_or(&stem);
    for (oid, keys) in orgs.iter() {
        if keys.iter().any(|k| {
            k == corp_domain
                || k == &stem
                || (stem_head.len() >= 4 && (k == stem_head || k.contains(stem_head)))
        }) {
            return Ok(Some(oid.clone()));
        }
    }
    let id = format!("ent:org:domain:{}", slugify(corp_domain));
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO entities(id,kind,domain,name,summary,aliases_json,updated_at)
         VALUES(?1,'org',?2,?3,'企业邮箱域名自动识别组织',?4,?5)",
        params![
            id,
            kb_domain,
            corp_domain,
            serde_json::json!([corp_domain, stem]).to_string(),
            ts
        ],
    )?;
    if inserted > 0 {
        report.entities_created += 1;
    }
    orgs.push((id.clone(), vec![corp_domain.to_owned(), stem]));
    Ok(Some(id))
}

fn load_entity_kinds(conn: &Connection) -> Result<HashMap<String, String>, StoreError> {
    let mut map = HashMap::new();
    let mut stmt = conn.prepare("SELECT id, kind FROM entities")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, kind) = row?;
        map.insert(id, kind);
    }
    Ok(map)
}

fn accumulate_interaction(
    acc: &mut HashMap<(String, String), (f64, String, String, String)>,
    p1: &str,
    p2: &str,
    weight: f64,
    aid: &str,
    title: &str,
    ts: &str,
) {
    if p1 == p2 {
        return;
    }
    let key = if p1 < p2 {
        (p1.to_owned(), p2.to_owned())
    } else {
        (p2.to_owned(), p1.to_owned())
    };
    acc.entry(key)
        .and_modify(|(w, a, t, last)| {
            *w += weight;
            if ts >= last.as_str() {
                *a = aid.to_owned();
                *t = title.to_owned();
                *last = ts.to_owned();
            }
        })
        .or_insert_with(|| (weight, aid.to_owned(), title.to_owned(), ts.to_owned()));
}

fn entity_tail_slug(id: &str) -> Option<&str> {
    let tail = id.rsplit(':').next()?.trim();
    (!tail.is_empty()).then_some(tail)
}

fn parse_structured_doc_people(text: &str, kind: &str) -> Vec<(String, &'static str, f64)> {
    let mut out: Vec<(String, &'static str, f64)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for line in text.lines().take(35) {
        let trimmed = line.trim().trim_start_matches(['-', '*', '•', ' ']);
        if matches!(kind, "feishu_doc" | "feishu_wiki") {
            for segment in trimmed.split('·') {
                let seg = segment.trim();
                for (prefix, role, weight) in [
                    ("负责人:", "doc_owner", 0.9),
                    ("负责人：", "doc_owner", 0.9),
                    ("创建者:", "doc_owner", 0.9),
                    ("创建者：", "doc_owner", 0.9),
                    ("所有者:", "doc_owner", 0.9),
                    ("所有者：", "doc_owner", 0.9),
                    ("最近编辑:", "doc_editor", 0.7),
                    ("最近编辑：", "doc_editor", 0.7),
                    ("编辑者:", "doc_editor", 0.7),
                    ("编辑者：", "doc_editor", 0.7),
                ] {
                    if let Some(rest) = seg.strip_prefix(prefix) {
                        for name in split_person_list(rest) {
                            let key = name.to_ascii_lowercase();
                            if seen.insert(key) {
                                out.push((name, role, weight));
                            }
                        }
                    }
                }
            }
        } else if matches!(kind, "git_pr" | "git_issue" | "git_activity") {
            for (prefix, role, weight) in [
                ("作者:", "git_author", 0.9),
                ("作者：", "git_author", 0.9),
                ("Author:", "git_author", 0.9),
                ("审阅:", "git_reviewer", 0.7),
                ("审阅：", "git_reviewer", 0.7),
                ("Reviewer:", "git_reviewer", 0.7),
                ("Assignee:", "git_assignee", 0.8),
            ] {
                if let Some(rest) = trimmed.strip_prefix(prefix) {
                    for name in split_person_list(rest) {
                        let key = name.to_ascii_lowercase();
                        if seen.insert(key) {
                            out.push((name, role, weight));
                        }
                    }
                }
            }
        } else if kind == "project_event" {
            for marker in [
                "干系人：",
                "干系人:",
                "负责人：",
                "负责人:",
                "参与人：",
                "参与人:",
            ] {
                if let Some(pos) = trimmed.find(marker) {
                    let rest = &trimmed[pos + marker.len()..];
                    let end = rest
                        .find(['）', ')', '。', '\n', '；', ';'])
                        .unwrap_or(rest.len());
                    for name in split_person_list(&rest[..end]) {
                        let key = name.to_ascii_lowercase();
                        if seen.insert(key) {
                            out.push((name, "event_stakeholder", 0.85));
                        }
                    }
                }
            }
        }
    }
    out
}

fn split_person_list(raw: &str) -> Vec<String> {
    raw.split(['、', ',', '，', '/', ';', '；'])
        .map(|s| s.trim().trim_start_matches('@').trim())
        .filter(|s| !s.is_empty() && s.chars().count() <= 48)
        .map(str::to_owned)
        .collect()
}

pub(crate) fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in raw.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || (0x4e00..=0x9fff).contains(&(ch as u32)) {
            out.push(ch);
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    out.trim_end_matches('-').to_owned()
}

fn format_mtime_date(mtime: i64) -> String {
    if mtime <= 0 {
        return String::new();
    }
    // Howard Hinnant civil_from_days (UTC YYYY-MM-DD) without adding a datetime crate dependency.
    let z = mtime.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod utf8_tests {
    use super::*;

    #[test]
    fn person_lookup_keys_handles_fullwidth_cjk_parentheses_without_panicking() {
        let keys = person_lookup_keys("张明（工程组）");
        assert!(keys.contains(&"张明".to_owned()), "keys={keys:?}");
        assert!(keys.contains(&"工程组".to_owned()), "keys={keys:?}");

        let mixed = person_lookup_keys("Alex（产品）");
        assert!(mixed.contains(&"alex".to_owned()), "mixed={mixed:?}");
        assert!(mixed.contains(&"产品".to_owned()), "mixed={mixed:?}");
    }

    #[test]
    fn generic_alias_that_names_the_entity_itself_is_not_pollution() {
        let own = alias_names_entity_itself;
        assert!(own(
            "ent:proj:compliance-cra",
            "安全与合规（Compliance · 含 EU CRA）",
            "compliance"
        ));
        assert!(own(
            "ent:proj:x",
            "Harbor Component Register",
            "component register"
        ));
        assert!(!own("ent:acme", "Acme Harbor", "fms"));
        // Substrings are not words: "systems" must not exempt "system".
        assert!(!own("ent:org:harbor-systems", "Harbor Systems", "system"));
    }

    #[test]
    fn relation_crud_validates_and_filters_by_kind_and_confidence() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::create(dir.path().join("kb.sqlite")).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:person:owner','person','work:main','Owner','Owner','[]','2026-12-01'),
                       ('ent:person:alex','person','work:main','Alex','Lead','[]','2026-12-01'),
                       ('ent:person:kin','person','personal:life','Kin','Family','[]','2026-12-01'),
                       ('ent:proj:alpha','project','work:project:alpha','Alpha','Alpha','[]','2026-12-01'),
                       ('ent:proj:core','project','work:project:core','Core','Core','[]','2026-12-01');
                     INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle) VALUES
                       ('art:doc:1','markdown','repo_doc','work:project:alpha','ent:proj:alpha','repo:demo','file:///a.md','Doc 1','s',1765000000,'standard','canonical');",
                )?;
                Ok(())
            })
            .unwrap();

        // Reject invalid rel, missing entity, missing artifact, and standard visibility on family_of.
        assert!(
            set_relation(
                &store,
                &RelationSetInput {
                    src: "ent:person:owner".into(),
                    rel: "made_up_rel".into(),
                    dst: "ent:person:alex".into(),
                    weight: 1.0,
                    confidence: RelationConfidence::Curated,
                    evidence_artifact: None,
                    evidence_quote: String::new(),
                    visibility: None,
                    note: String::new(),
                }
            )
            .is_err()
        );
        assert!(
            set_relation(
                &store,
                &RelationSetInput {
                    src: "ent:person:missing".into(),
                    rel: "manages".into(),
                    dst: "ent:person:alex".into(),
                    weight: 1.0,
                    confidence: RelationConfidence::Curated,
                    evidence_artifact: None,
                    evidence_quote: String::new(),
                    visibility: None,
                    note: String::new(),
                }
            )
            .is_err()
        );
        assert!(
            set_relation(
                &store,
                &RelationSetInput {
                    src: "ent:person:owner".into(),
                    rel: "family_of".into(),
                    dst: "ent:person:kin".into(),
                    weight: 1.0,
                    confidence: RelationConfidence::Curated,
                    evidence_artifact: None,
                    evidence_quote: String::new(),
                    visibility: Some("standard".into()),
                    note: String::new(),
                }
            )
            .is_err()
        );
        assert!(
            set_relation(
                &store,
                &RelationSetInput {
                    src: "ent:proj:alpha".into(),
                    rel: "feeds_into".into(),
                    dst: "ent:proj:core".into(),
                    weight: 0.9,
                    confidence: RelationConfidence::Inferred,
                    evidence_artifact: Some("art:nonexistent".into()),
                    evidence_quote: "quote".into(),
                    visibility: None,
                    note: String::new(),
                }
            )
            .is_err()
        );

        // Valid person-person (curated), private family_of (auto private_self), and project-project.
        let p_rel = set_relation(
            &store,
            &RelationSetInput {
                src: "ent:person:owner".into(),
                rel: "collaborates_with".into(),
                dst: "ent:person:alex".into(),
                weight: 0.95,
                confidence: RelationConfidence::Curated,
                evidence_artifact: Some("art:doc:1".into()),
                evidence_quote: "Co-leads delivery".into(),
                visibility: Some("standard".into()),
                note: "Weekly architecture sync".into(),
            },
        )
        .unwrap();
        assert_eq!(p_rel.confidence, "curated");
        assert_eq!(p_rel.visibility, "standard");
        assert_eq!(p_rel.note, "Weekly architecture sync");
        let meta: serde_json::Value = serde_json::from_str(&p_rel.meta_json).unwrap();
        assert_eq!(meta["curated"], serde_json::json!(true));

        let fam = set_relation(
            &store,
            &RelationSetInput {
                src: "ent:person:owner".into(),
                rel: "family_of".into(),
                dst: "ent:person:kin".into(),
                weight: 1.0,
                confidence: RelationConfidence::Curated,
                evidence_artifact: None,
                evidence_quote: String::new(),
                visibility: None,
                note: "Private family".into(),
            },
        )
        .unwrap();
        assert_eq!(fam.visibility, "private_self");

        let proj_rel = set_relation(
            &store,
            &RelationSetInput {
                src: "ent:proj:alpha".into(),
                rel: "feeds_into".into(),
                dst: "ent:proj:core".into(),
                weight: 0.88,
                confidence: RelationConfidence::Inferred,
                evidence_artifact: Some("art:doc:1".into()),
                evidence_quote: "Alpha feeds into Core".into(),
                visibility: None,
                note: "Shared roadmap".into(),
            },
        )
        .unwrap();
        assert_eq!(proj_rel.confidence, "inferred");

        let pool = store.read_pool().unwrap();
        let pp = list_relations(
            &pool,
            &RelationListFilter {
                kind: RelationKindFilter::PersonPerson,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(pp.len(), 2);

        let pj = list_relations(
            &pool,
            &RelationListFilter {
                kind: RelationKindFilter::ProjectProject,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(pj.len(), 1);
        assert_eq!(pj[0].rel, "feeds_into");

        let curated_only = list_relations(
            &pool,
            &RelationListFilter {
                confidence: Some(RelationConfidence::Curated),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(curated_only.len(), 2);

        assert!(delete_relation(&store, "ent:proj:alpha", "feeds_into", "ent:proj:core").unwrap());
        assert!(!delete_relation(&store, "ent:proj:alpha", "feeds_into", "ent:proj:core").unwrap());
    }

    #[test]
    fn work_only_hides_family_of_private_self_and_personal_domain_edges() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::create(dir.path().join("kb.sqlite")).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:person:owner','person','work:main','Owner','Owner','[]','2026-12-01'),
                       ('ent:person:workcol','person','work:main','Work Colleague','Architect','[]','2026-12-01'),
                       ('ent:person:mentor','person','work:main','Private Mentor','Mentor','[]','2026-12-01'),
                       ('ent:person:family','person','personal:life','Family Member','Family','[]','2026-12-01');
                     INSERT INTO relations(src,dst,rel,weight,confidence,evidence_quote,meta_json,first_seen,last_seen) VALUES
                       ('ent:person:owner','ent:person:workcol','collaborates_with',1.0,'curated','work','{\"curated\":true,\"visibility\":\"standard\"}','2026-12-01','2026-12-01'),
                       ('ent:person:owner','ent:person:mentor','advises',1.0,'curated','priv','{\"curated\":true,\"visibility\":\"private_self\"}','2026-12-01','2026-12-01'),
                       ('ent:person:owner','ent:person:workcol','family_of',1.0,'curated','fam','{\"curated\":true,\"visibility\":\"standard\"}','2026-12-01','2026-12-01'),
                       ('ent:person:owner','ent:person:family','collaborates_with',1.0,'curated','pers','{\"curated\":true,\"visibility\":\"standard\"}','2026-12-01','2026-12-01');",
                )?;
                Ok(())
            })
            .unwrap();

        let pool = store.read_pool().unwrap();
        let work_card = entity_card(&pool, AccessScope::WorkOnly, "ent:person:owner", 50, false)
            .unwrap()
            .unwrap();
        assert_eq!(work_card.outgoing.len(), 1);
        assert_eq!(work_card.outgoing[0].rel, "collaborates_with");
        assert_eq!(work_card.outgoing[0].peer_id, "ent:person:workcol");
        assert_eq!(work_card.outgoing[0].confidence, "curated");

        let work_graph =
            graph_view(&pool, AccessScope::WorkOnly, &GraphQuery::new("ent:person:owner")).unwrap();
        assert_eq!(work_graph.edges.len(), 1);
        assert!(work_graph.edges.iter().all(|e| e.rel != "family_of"));
        assert!(work_graph.nodes.iter().all(|n| n.id != "ent:person:family"));
        assert!(work_graph.nodes.iter().all(|n| n.id != "ent:person:mentor"));

        let owner_card = entity_card(&pool, AccessScope::Owner, "ent:person:owner", 50, false)
            .unwrap()
            .unwrap();
        assert_eq!(owner_card.outgoing.len(), 4);
    }
}
