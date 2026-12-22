//! Full-corpus and incremental L3 semantic ontology extraction primitives.
//!
//! Design boundary:
//! - Pure Rust owns context-pack partitioning, prompt rendering, JSON schema parsing,
//!   strict evidence-quote grounding checks, entity resolution/merging, and transactional
//!   persistence (`ontology_l3_runs`).
//! - Model invocation happens outside `ut-kb` (via `ut-hub`'s `NodeHub::one_shot` background
//!   worker or `ut kb ontology --export-packs` / `--apply-l3` workflows), preserving zero
//!   credentials and zero model loops inside `ut-kb`.
//! - Every L3 entity and relation MUST cite a real non-private `evidence_artifact` and a
//!   verifiable `evidence_quote` grounded in that artifact's text. Ungrounded proposals are
//!   rejected and counted rather than silently polluting the graph.

use crate::model::{RelationConfidence, RelationKind};
use crate::ontology::{
    RelationInput, is_private_domain, merge_entity_tx, person_lookup_keys, slugify,
    upsert_relation_tx,
};
use crate::store::{ReadPool, Store, StoreError};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const L3_PROMPT_VERSION: &str = "l3-v1";

const ALLOWED_ENTITY_KINDS: &[&str] = &[
    "org",
    "program",
    "project",
    "workstream",
    "person",
    "deliverable",
    "tension",
    "event",
];

const ALLOWED_RELATIONS: &[&str] = &[
    "belongs_to",
    "owns_workstream",
    "role_in",
    "participates_in",
    "interacts_with",
    "client_of",
    "partner_of",
    "competes_with",
    "delivers",
    "blocks",
    "depends_on",
    "conflicts_with",
    "mitigates",
    "affects",
    "reports_to",
    "manages",
    "collaborates_with",
    "aligned_with",
    "escalates_to",
    "advises",
    "client_contact_of",
    "evolves_from",
    "shares_resource_with",
    "constrains",
    "feeds_into",
    "mirrors",
];

const GENERIC_BLOCKED_ALIASES: &[&str] = &[
    "fms",
    "ecs",
    "tos",
    "wms",
    "mes",
    "erp",
    "scheduler",
    "scheduling",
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackBuildOptions {
    pub project_filter: Option<String>,
    pub force: bool,
    pub max_chars_per_pack: usize,
    pub max_artifacts_per_pack: usize,
    pub max_chars_per_artifact: usize,
    pub include_unattributed: bool,
}

impl Default for PackBuildOptions {
    fn default() -> Self {
        Self {
            project_filter: None,
            force: false,
            max_chars_per_pack: 26_000,
            max_artifacts_per_pack: 16,
            max_chars_per_artifact: 3_600,
            include_unattributed: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalEntityHint {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackArtifact {
    pub id: String,
    pub kind: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub title: String,
    pub uri: String,
    pub mtime: i64,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct L3Pack {
    pub pack_key: String,
    pub label: String,
    pub domain: String,
    pub content_fp: String,
    pub prompt_version: String,
    pub primary_entity_id: Option<String>,
    pub canonical_entities: Vec<CanonicalEntityHint>,
    pub artifacts: Vec<PackArtifact>,
    pub prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct L3EntityProposal {
    pub id: String,
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub evidence_artifact: String,
    pub evidence_quote: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct L3RelationProposal {
    pub src: String,
    pub dst: String,
    pub rel: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub evidence_artifact: String,
    pub evidence_quote: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct L3MergeProposal {
    pub alias_id: String,
    pub canonical_id: String,
    #[serde(default)]
    pub reason: String,
    pub evidence_artifact: String,
    pub evidence_quote: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct L3ExtractionPayload {
    pub pack_key: String,
    #[serde(default)]
    pub content_fp: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub artifact_count: Option<u64>,
    #[serde(default)]
    pub entities: Vec<L3EntityProposal>,
    #[serde(default)]
    pub relations: Vec<L3RelationProposal>,
    #[serde(default)]
    pub merges: Vec<L3MergeProposal>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct L3ApplyReport {
    pub pack_key: String,
    pub entities_created: u64,
    pub entities_updated: u64,
    pub relations_written: u64,
    pub merges_applied: u64,
    pub rejected_ungrounded: u64,
    pub rejected_invalid: u64,
    pub skipped_noise: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct OntologyStats {
    pub work_artifacts_total: u64,
    pub entities_total: u64,
    pub entities_connected: u64,
    pub projects_total: u64,
    pub projects_connected: u64,
    pub entities_by_kind: BTreeMap<String, u64>,
    pub relations_by_rel: BTreeMap<String, u64>,
    pub relations_by_confidence: BTreeMap<String, u64>,
    pub l3_packs_completed: u64,
    pub l3_entities_written: u64,
    pub l3_relations_written: u64,
    pub l3_rejected_ungrounded: u64,
    pub entity_merges_total: u64,
}

struct RawWorkArtifact {
    id: String,
    kind: String,
    domain: String,
    entity_id: Option<String>,
    title: String,
    summary: String,
    uri: String,
    mtime: i64,
    content_sha256: String,
}

/// Builds deterministic, entity-coherent L3 context packs across all eligible work artifacts.
/// Private/study/DM records and duplicate repo worktree clones are excluded.
pub fn build_l3_packs(pool: &ReadPool, opts: &PackBuildOptions) -> Result<Vec<L3Pack>, StoreError> {
    pool.with_connection(|conn| build_l3_packs_conn(conn, opts))
}

fn build_l3_packs_conn(
    conn: &Connection,
    opts: &PackBuildOptions,
) -> Result<Vec<L3Pack>, StoreError> {
    let completed = load_completed_l3_runs(conn)?;
    let entity_catalog = load_canonical_catalog(conn)?;
    let filter_norm = opts
        .project_filter
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let mut stmt = conn.prepare(
        "SELECT a.id, a.kind, a.domain, a.entity_id, a.title, a.summary, a.uri, a.mtime, a.content_sha256
         FROM artifacts a
         WHERE a.lifecycle = 'canonical'
           AND a.sensitivity != 'private_self'
           AND a.kind != 'feishu_dm'
           AND a.domain NOT IN ('study:personal', 'self', 'work:personal-dev')
           AND a.domain NOT LIKE 'personal:%'
           AND a.domain NOT LIKE 'study:%'
           AND COALESCE(a.entity_id, '') NOT LIKE 'ent:repo:sstudiobot-%'
           AND NOT EXISTS(
             SELECT 1 FROM human_overrides h
             WHERE h.target_key IN ('doc:'||a.id, 'artifact:'||a.id, a.id)
               AND h.verdict = 'noise'
           )
         ORDER BY a.mtime DESC, a.id ASC",
    )?;
    let all_rows = stmt
        .query_map([], |r| {
            Ok(RawWorkArtifact {
                id: r.get(0)?,
                kind: r.get(1)?,
                domain: r.get(2)?,
                entity_id: r.get(3)?,
                title: r.get(4)?,
                summary: r.get(5)?,
                uri: r.get(6)?,
                mtime: r.get(7)?,
                content_sha256: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    // Group into logical clusters: dedicated entity buckets, or sub-clustered giant catch-alls.
    let mut clusters: BTreeMap<String, (String, Option<String>, Vec<RawWorkArtifact>)> =
        BTreeMap::new();
    for art in all_rows {
        if art.entity_id.is_none() && !opts.include_unattributed {
            continue;
        }
        let (cluster_key, label, primary_eid) = assign_cluster(&art, &entity_catalog);
        if let Some(ref flt) = filter_norm {
            let matches_filter = cluster_key.to_ascii_lowercase().contains(flt)
                || label.to_ascii_lowercase().contains(flt)
                || art.domain.to_ascii_lowercase().contains(flt)
                || art
                    .entity_id
                    .as_deref()
                    .is_some_and(|e| e.to_ascii_lowercase().contains(flt))
                || art.title.to_ascii_lowercase().contains(flt);
            if !matches_filter {
                continue;
            }
        }
        clusters
            .entry(cluster_key)
            .or_insert_with(|| (label, primary_eid, Vec::new()))
            .2
            .push(art);
    }

    let max_chars = opts.max_chars_per_pack.max(4_000);
    let max_arts = opts.max_artifacts_per_pack.max(1);
    let max_per_art = opts.max_chars_per_artifact.max(600);

    let mut packs = Vec::new();
    for (cluster_key, (label, primary_eid, mut items)) in clusters {
        // Order highest-signal kinds first, then newest mtime first.
        items.sort_by(|a, b| {
            kind_priority(&a.kind)
                .cmp(&kind_priority(&b.kind))
                .then_with(|| b.mtime.cmp(&a.mtime))
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut chunks_of_items: Vec<Vec<(RawWorkArtifact, String)>> = Vec::new();
        let mut cur_batch: Vec<(RawWorkArtifact, String)> = Vec::new();
        let mut cur_chars: usize = 0;

        for art in items {
            let excerpt = load_artifact_excerpt(conn, &art, max_per_art)?;
            if excerpt.trim().len() < 24 {
                continue;
            }
            let cost = excerpt.chars().count() + art.title.chars().count() + 120;
            if !cur_batch.is_empty()
                && (cur_batch.len() >= max_arts || cur_chars + cost > max_chars)
            {
                chunks_of_items.push(std::mem::take(&mut cur_batch));
                cur_chars = 0;
            }
            cur_chars += cost;
            cur_batch.push((art, excerpt));
        }
        if !cur_batch.is_empty() {
            chunks_of_items.push(cur_batch);
        }

        let total_parts = chunks_of_items.len();
        for (idx, batch) in chunks_of_items.into_iter().enumerate() {
            let pack_key = if total_parts == 1 {
                cluster_key.clone()
            } else {
                format!("{cluster_key}#{}", idx + 1)
            };
            let content_fp = compute_pack_fp(&batch);
            if !opts.force
                && let Some((prev_fp, prev_pv)) = completed.get(&pack_key)
                && prev_fp == &content_fp
                && prev_pv == L3_PROMPT_VERSION
            {
                continue;
            }
            let pack_domain = batch
                .first()
                .map(|(a, _)| a.domain.clone())
                .unwrap_or_else(|| "work:main".into());
            let pack_artifacts: Vec<PackArtifact> = batch
                .into_iter()
                .map(|(a, excerpt)| PackArtifact {
                    id: a.id,
                    kind: a.kind,
                    domain: a.domain,
                    entity_id: a.entity_id,
                    title: a.title,
                    uri: a.uri,
                    mtime: a.mtime,
                    excerpt,
                })
                .collect();
            let hints = select_relevant_hints(
                conn,
                &entity_catalog,
                primary_eid.as_deref(),
                &pack_domain,
                &pack_artifacts,
            )?;
            let part_label = if total_parts == 1 {
                label.clone()
            } else {
                format!("{label} ({}/{})", idx + 1, total_parts)
            };
            let prompt = render_l3_prompt(
                &pack_key,
                &part_label,
                &pack_domain,
                primary_eid.as_deref(),
                &hints,
                &pack_artifacts,
            );
            packs.push(L3Pack {
                pack_key,
                label: part_label,
                domain: pack_domain,
                content_fp,
                prompt_version: L3_PROMPT_VERSION.into(),
                primary_entity_id: primary_eid.clone(),
                canonical_entities: hints,
                artifacts: pack_artifacts,
                prompt,
            });
        }
    }
    Ok(packs)
}

/// Parses an LLM text response (with or without ```json fences) into `L3ExtractionPayload`.
pub fn parse_l3_json(raw: &str) -> Result<L3ExtractionPayload, StoreError> {
    let trimmed = raw.trim();
    let candidate = extract_json_object(trimmed).unwrap_or(trimmed);
    serde_json::from_str::<L3ExtractionPayload>(candidate)
        .map_err(|e| StoreError::Invalid(format!("invalid L3 extraction JSON: {e}")))
}

/// Strictly validates grounding and applies an L3 semantic extraction batch transactionally.
pub fn apply_l3_extraction(
    store: &Store,
    payload: &L3ExtractionPayload,
) -> Result<L3ApplyReport, StoreError> {
    store.transaction(|tx| apply_l3_extraction_tx(tx, payload))
}

fn apply_l3_extraction_tx(
    tx: &rusqlite::Transaction<'_>,
    payload: &L3ExtractionPayload,
) -> Result<L3ApplyReport, StoreError> {
    let mut report = L3ApplyReport {
        pack_key: payload.pack_key.clone(),
        ..Default::default()
    };

    // Cache loaded artifact verification texts and privacy checks within this transaction.
    let mut art_cache: HashMap<String, Option<(String, String, i64)>> = HashMap::new();
    let mut name_index = load_entity_resolution_index(tx)?;
    let mut id_remap: HashMap<String, String> = HashMap::new();

    // 1. Validate and upsert proposed entities.
    for prop in &payload.entities {
        let kind = prop.kind.trim().to_ascii_lowercase();
        let name = prop.name.trim();
        if !ALLOWED_ENTITY_KINDS.contains(&kind.as_str())
            || name.is_empty()
            || name.chars().count() > 120
        {
            report.rejected_invalid += 1;
            continue;
        }
        let Some((art_domain, art_text, art_mtime)) =
            load_verifiable_artifact(tx, &mut art_cache, prop.evidence_artifact.trim())?
        else {
            report.rejected_ungrounded += 1;
            continue;
        };
        if !verify_quote_grounding(&prop.evidence_quote, &art_text) {
            report.rejected_ungrounded += 1;
            continue;
        }
        if is_target_marked_noise(tx, prop.id.trim())? {
            report.skipped_noise += 1;
            continue;
        }

        let canonical_id = resolve_or_upsert_l3_entity(
            tx,
            &mut name_index,
            prop,
            &kind,
            &art_domain,
            art_mtime,
            &mut report,
        )?;
        if !prop.id.trim().is_empty() {
            id_remap.insert(prop.id.trim().to_owned(), canonical_id);
        }
    }

    // 2. Validate and apply proposed relations.
    for rel in &payload.relations {
        let rel_type = rel.rel.trim().to_ascii_lowercase();
        if !ALLOWED_RELATIONS.contains(&rel_type.as_str())
            || !RelationKind::parse(&rel_type).is_some_and(RelationKind::is_l3_work_allowed)
        {
            report.rejected_invalid += 1;
            continue;
        }
        let Some((_, art_text, art_mtime)) =
            load_verifiable_artifact(tx, &mut art_cache, rel.evidence_artifact.trim())?
        else {
            report.rejected_ungrounded += 1;
            continue;
        };
        if !verify_quote_grounding(&rel.evidence_quote, &art_text) {
            report.rejected_ungrounded += 1;
            continue;
        }

        let Some(src_id) = resolve_endpoint_id(tx, &id_remap, &name_index, &rel.src)? else {
            report.rejected_invalid += 1;
            continue;
        };
        let Some(dst_id) = resolve_endpoint_id(tx, &id_remap, &name_index, &rel.dst)? else {
            report.rejected_invalid += 1;
            continue;
        };
        if src_id == dst_id {
            report.rejected_invalid += 1;
            continue;
        }
        let override_key = format!("rel:{src_id}|{rel_type}|{dst_id}");
        if is_target_marked_noise(tx, &override_key)? {
            report.skipped_noise += 1;
            continue;
        }

        let mut meta = serde_json::Map::new();
        meta.insert(
            "source".into(),
            serde_json::Value::String("l3_semantic".into()),
        );
        meta.insert(
            "pack_key".into(),
            serde_json::Value::String(payload.pack_key.clone()),
        );
        if let Some(role) = rel.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            meta.insert("role".into(), serde_json::Value::String(role.into()));
        }
        if let Some(status) = rel
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            meta.insert("status".into(), serde_json::Value::String(status.into()));
        }
        if let Some(note) = rel.note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            meta.insert("note".into(), serde_json::Value::String(note.into()));
        }

        upsert_relation_tx(
            tx,
            &RelationInput {
                src: src_id,
                dst: dst_id,
                rel: rel_type,
                weight: 0.9,
                confidence: RelationConfidence::Inferred,
                evidence_artifact: Some(rel.evidence_artifact.trim().to_owned()),
                evidence_quote: rel.evidence_quote.trim().to_owned(),
                meta_json: serde_json::Value::Object(meta).to_string(),
                observed_at: format_epoch_date(art_mtime),
            },
        )?;
        report.relations_written += 1;
    }

    // 3. Validate and apply cross-source `same_as` entity merges.
    for merge in &payload.merges {
        let Some((_, art_text, art_mtime)) =
            load_verifiable_artifact(tx, &mut art_cache, merge.evidence_artifact.trim())?
        else {
            report.rejected_ungrounded += 1;
            continue;
        };
        if !verify_quote_grounding(&merge.evidence_quote, &art_text) {
            report.rejected_ungrounded += 1;
            continue;
        }
        let Some(alias_id) = resolve_endpoint_id(tx, &id_remap, &name_index, &merge.alias_id)?
        else {
            report.rejected_invalid += 1;
            continue;
        };
        let Some(canon_id) = resolve_endpoint_id(tx, &id_remap, &name_index, &merge.canonical_id)?
        else {
            report.rejected_invalid += 1;
            continue;
        };
        if merge_entity_tx(
            tx,
            &alias_id,
            &canon_id,
            merge.reason.trim(),
            RelationConfidence::Inferred,
            Some(merge.evidence_artifact.trim()),
            &format_epoch_date(art_mtime),
        )? {
            report.merges_applied += 1;
            id_remap.insert(alias_id, canon_id);
        }
    }

    // 4. Record L3 run ledger for incremental idempotency.
    let fp = payload.content_fp.as_deref().unwrap_or("");
    let model = payload.model.as_deref().unwrap_or("");
    let art_cnt = payload.artifact_count.unwrap_or(0) as i64;
    tx.execute(
        "INSERT OR REPLACE INTO ontology_l3_runs(
           pack_key, content_fp, prompt_version, model, artifact_count,
           entities_written, relations_written, merges_applied, rejected_ungrounded, updated_at
         ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,datetime('now'))",
        params![
            payload.pack_key,
            fp,
            L3_PROMPT_VERSION,
            model,
            art_cnt,
            (report.entities_created + report.entities_updated) as i64,
            report.relations_written as i64,
            report.merges_applied as i64,
            report.rejected_ungrounded as i64,
        ],
    )?;

    Ok(report)
}

/// Returns comprehensive full-corpus ontology coverage metrics.
pub fn ontology_stats(pool: &ReadPool) -> Result<OntologyStats, StoreError> {
    pool.with_connection(|conn| {
        let work_artifacts_total = conn.query_row(
            "SELECT COUNT(*) FROM artifacts
             WHERE lifecycle='canonical' AND sensitivity!='private_self'
               AND kind!='feishu_dm' AND domain NOT LIKE 'study:%'
               AND domain NOT LIKE 'personal:%' AND domain!='self'
               AND domain!='work:personal-dev'
               AND COALESCE(entity_id,'') NOT LIKE 'ent:repo:sstudiobot-%'",
            [],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let entities_total =
            conn.query_row("SELECT COUNT(*) FROM entities", [], |r| r.get::<_, i64>(0))? as u64;
        let entities_connected = conn.query_row(
            "SELECT COUNT(DISTINCT id) FROM (
               SELECT src AS id FROM relations WHERE src LIKE 'ent:%'
               UNION
               SELECT dst AS id FROM relations WHERE dst LIKE 'ent:%'
             )",
            [],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let projects_total = conn.query_row(
            "SELECT COUNT(*) FROM entities WHERE kind IN ('project','program','workstream')",
            [],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let projects_connected = conn.query_row(
            "SELECT COUNT(DISTINCT e.id) FROM entities e
             WHERE e.kind IN ('project','program','workstream')
               AND EXISTS(SELECT 1 FROM relations r WHERE r.src=e.id OR r.dst=e.id)",
            [],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let mut stats = OntologyStats {
            work_artifacts_total,
            entities_total,
            entities_connected,
            projects_total,
            projects_connected,
            ..Default::default()
        };

        let mut estmt = conn.prepare("SELECT kind, COUNT(*) FROM entities GROUP BY kind")?;
        for row in estmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (k, c) = row?;
            stats.entities_by_kind.insert(k, c as u64);
        }
        let mut rstmt = conn.prepare("SELECT rel, COUNT(*) FROM relations GROUP BY rel")?;
        for row in rstmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (k, c) = row?;
            stats.relations_by_rel.insert(k, c as u64);
        }
        let has_conf: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('relations') WHERE name='confidence')",
            [],
            |r| r.get(0),
        )?;
        if has_conf {
            let mut cstmt =
                conn.prepare("SELECT confidence, COUNT(*) FROM relations GROUP BY confidence")?;
            for row in cstmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (k, c) = row?;
                stats.relations_by_confidence.insert(k, c as u64);
            }
        }
        let has_l3: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ontology_l3_runs')",
            [],
            |r| r.get(0),
        )?;
        if has_l3 {
            let (packs, ents, rels, rej): (i64, i64, i64, i64) = conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(entities_written),0), COALESCE(SUM(relations_written),0), COALESCE(SUM(rejected_ungrounded),0)
                 FROM ontology_l3_runs",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            stats.l3_packs_completed = packs as u64;
            stats.l3_entities_written = ents as u64;
            stats.l3_relations_written = rels as u64;
            stats.l3_rejected_ungrounded = rej as u64;
        }
        let has_merges: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='entity_merges')",
            [],
            |r| r.get(0),
        )?;
        if has_merges {
            stats.entity_merges_total = conn.query_row(
                "SELECT COUNT(*) FROM entity_merges",
                [],
                |r| r.get::<_, i64>(0),
            )? as u64;
        }
        Ok(stats)
    })
}

/// Verifies that an LLM-supplied `evidence_quote` is genuinely grounded in `artifact_text`.
pub fn verify_quote_grounding(quote: &str, artifact_text: &str) -> bool {
    let norm_quote = normalize_for_grounding(quote);
    if norm_quote.chars().count() < 4 {
        return false;
    }
    let norm_text = normalize_for_grounding(artifact_text);
    if norm_text.is_empty() {
        return false;
    }
    if norm_text.contains(&norm_quote) {
        return true;
    }
    // Fallback for minor ellipses or punctuation normalization: require >= 65% token/bigram coverage.
    let tokens = grounding_tokens(&norm_quote);
    if tokens.is_empty() {
        return false;
    }
    let hits = tokens
        .iter()
        .filter(|t| norm_text.contains(t.as_str()))
        .count();
    (hits as f64) / (tokens.len() as f64) >= 0.65
}

fn normalize_for_grounding(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() || is_cjk(*c))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF)
}

fn grounding_tokens(norm: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = norm.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if is_cjk(chars[i]) {
            if i + 1 < chars.len() && is_cjk(chars[i + 1]) {
                out.push(chars[i..=i + 1].iter().collect());
            } else {
                out.push(chars[i].to_string());
            }
            i += 1;
        } else {
            let start = i;
            while i < chars.len() && !is_cjk(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if word.len() >= 3 {
                out.push(word);
            }
        }
    }
    out
}

fn kind_priority(kind: &str) -> u8 {
    match kind {
        "feishu_mail" => 0,
        "project_event" => 1,
        "feishu_doc" | "feishu_wiki" => 2,
        "feishu_chat" => 3,
        "session_digest" => 4,
        "pptx" | "docx" | "pdf" => 5,
        "markdown" | "ai_artifact" => 6,
        "git_pr" | "git_issue" | "git_activity" => 7,
        _ => 8,
    }
}

fn assign_cluster(
    art: &RawWorkArtifact,
    catalog: &HashMap<String, CanonicalEntityHint>,
) -> (String, String, Option<String>) {
    if let Some(eid) = art.entity_id.as_deref().filter(|s| !s.is_empty()) {
        // Sub-cluster giant catch-all buckets by URI directory/prefix so each pack stays cohesive.
        if matches!(
            eid,
            "ent:westwell" | "ent:archive-legacy" | "ent:repo:untread" | "ent:codex-archive"
        ) {
            if let Some(slug) = art.domain.strip_prefix("work:project:") {
                let candidate_eid = format!("ent:proj:{slug}");
                if let Some(hint) = catalog.get(&candidate_eid) {
                    return (
                        format!("pack:{candidate_eid}"),
                        hint.name.clone(),
                        Some(candidate_eid),
                    );
                }
            }
            let sub = uri_subcluster(&art.uri, &art.kind);
            let cname = catalog.get(eid).map(|c| c.name.as_str()).unwrap_or(eid);
            return (
                format!("pack:{eid}:{sub}"),
                format!("{cname} / {sub}"),
                Some(eid.to_owned()),
            );
        }
        let cname = catalog.get(eid).map(|c| c.name.as_str()).unwrap_or(eid);
        return (
            format!("pack:{eid}"),
            cname.to_owned(),
            Some(eid.to_owned()),
        );
    }
    if let Some(slug) = art.domain.strip_prefix("work:project:") {
        let candidate_eid = format!("ent:proj:{slug}");
        if let Some(hint) = catalog.get(&candidate_eid) {
            return (
                format!("pack:{candidate_eid}"),
                hint.name.clone(),
                Some(candidate_eid),
            );
        }
    }
    let sub = uri_subcluster(&art.uri, &art.kind);
    (
        format!("pack:unattributed:{}:{sub}", slugify(&art.domain)),
        format!("Unattributed {} / {sub}", art.domain),
        None,
    )
}

fn uri_subcluster(uri: &str, kind: &str) -> String {
    let cleaned = uri
        .trim_start_matches("file://")
        .trim_start_matches("feishu://")
        .trim_start_matches("mail://");
    let parts: Vec<&str> = cleaned
        .split('/')
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && !matches!(
                    *s,
                    "Users" | "sizes-studio" | "Documents" | "Desktop" | "work" | "personal"
                )
        })
        .collect();
    if parts.len() >= 2 {
        let dir = slugify(parts[parts.len() - 2]);
        if !dir.is_empty() {
            return dir.chars().take(32).collect();
        }
    }
    slugify(kind)
}

fn load_artifact_excerpt(
    conn: &Connection,
    art: &RawWorkArtifact,
    max_chars: usize,
) -> Result<String, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT heading, raw_text FROM chunks WHERE artifact_id=?1 ORDER BY ordinal ASC LIMIT 8",
    )?;
    let rows = stmt
        .query_map([&art.id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut buf = String::new();
    if !art.summary.trim().is_empty() {
        buf.push_str(art.summary.trim());
        buf.push('\n');
    }
    for (heading, text) in rows {
        if buf.chars().count() >= max_chars {
            break;
        }
        if !heading.trim().is_empty() {
            buf.push_str("## ");
            buf.push_str(heading.trim());
            buf.push('\n');
        }
        buf.push_str(text.trim());
        buf.push('\n');
    }
    Ok(buf.chars().take(max_chars).collect())
}

fn compute_pack_fp(batch: &[(RawWorkArtifact, String)]) -> String {
    let mut h = Sha256::new();
    h.update(L3_PROMPT_VERSION.as_bytes());
    let mut keys: Vec<(&str, &str, i64)> = batch
        .iter()
        .map(|(a, _)| (a.id.as_str(), a.content_sha256.as_str(), a.mtime))
        .collect();
    keys.sort();
    for (id, sha, mtime) in keys {
        h.update(id.as_bytes());
        h.update(b"|");
        h.update(sha.as_bytes());
        h.update(b"|");
        h.update(mtime.to_string().as_bytes());
        h.update(b"\n");
    }
    hex::encode(h.finalize())[..24].to_owned()
}

fn load_completed_l3_runs(
    conn: &Connection,
) -> Result<HashMap<String, (String, String)>, StoreError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ontology_l3_runs')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(HashMap::new());
    }
    let mut stmt =
        conn.prepare("SELECT pack_key, content_fp, prompt_version FROM ontology_l3_runs")?;
    let mut out = HashMap::new();
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (k, fp, pv) = row?;
        out.insert(k, (fp, pv));
    }
    Ok(out)
}

fn load_canonical_catalog(
    conn: &Connection,
) -> Result<HashMap<String, CanonicalEntityHint>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, kind, name, aliases_json FROM entities
         WHERE domain NOT IN ('study:personal', 'self')
           AND domain NOT LIKE 'personal:%'
           AND domain NOT LIKE 'study:%'",
    )?;
    let mut map = HashMap::new();
    for row in stmt.query_map([], |r| {
        let aliases_json: String = r.get(3)?;
        let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
        Ok(CanonicalEntityHint {
            id: r.get(0)?,
            kind: r.get(1)?,
            name: r.get(2)?,
            aliases,
        })
    })? {
        let hint = row?;
        map.insert(hint.id.clone(), hint);
    }
    Ok(map)
}

fn select_relevant_hints(
    conn: &Connection,
    catalog: &HashMap<String, CanonicalEntityHint>,
    primary_eid: Option<&str>,
    pack_domain: &str,
    artifacts: &[PackArtifact],
) -> Result<Vec<CanonicalEntityHint>, StoreError> {
    let mut chosen: BTreeMap<String, CanonicalEntityHint> = BTreeMap::new();
    // Always include orgs, projects, programs, workstreams, deliverables, tensions (capped).
    for hint in catalog.values() {
        if matches!(
            hint.kind.as_str(),
            "org" | "program" | "project" | "workstream" | "deliverable" | "tension"
        ) {
            chosen.insert(hint.id.clone(), hint.clone());
        }
    }
    // Include people already linked to primary_eid or mentioned in pack titles/excerpts.
    if let Some(peid) = primary_eid {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT CASE WHEN src=?1 THEN dst ELSE src END
             FROM relations WHERE (src=?1 OR dst=?1) LIMIT 60",
        )?;
        for row in stmt.query_map([peid], |r| r.get::<_, String>(0))? {
            let id = row?;
            if let Some(hint) = catalog.get(&id) {
                chosen.insert(hint.id.clone(), hint.clone());
            }
        }
    }
    let corpus_lower: String = artifacts
        .iter()
        .map(|a| format!("{} {}", a.title, a.excerpt))
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    for hint in catalog.values() {
        if hint.kind == "person" && chosen.len() < 160 {
            let nl = hint.name.to_lowercase();
            if nl.chars().count() >= 2 && corpus_lower.contains(&nl) {
                chosen.insert(hint.id.clone(), hint.clone());
            }
        }
    }
    // Keep prompt compact while retaining primary entity + orgs + projects + matched people.
    let mut out: Vec<CanonicalEntityHint> = chosen.into_values().collect();
    out.sort_by(|a, b| {
        let a_pri = primary_eid == Some(a.id.as_str());
        let b_pri = primary_eid == Some(b.id.as_str());
        b_pri
            .cmp(&a_pri)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.id.cmp(&b.id))
    });
    let _ = pack_domain;
    out.truncate(140);
    Ok(out)
}

fn render_l3_prompt(
    pack_key: &str,
    label: &str,
    domain: &str,
    primary_eid: Option<&str>,
    hints: &[CanonicalEntityHint],
    artifacts: &[PackArtifact],
) -> String {
    let mut s = String::new();
    s.push_str("You are an enterprise knowledge-graph ontology extractor.\n");
    s.push_str("Extract ONLY high-value, decision-grade entities and directed semantic relations from the source artifacts below. Do NOT extract trivial sentence-level triples.\n\n");
    s.push_str("## Allowed Entity Kinds\n");
    s.push_str("`org`, `program`, `project`, `workstream`, `person`, `deliverable` (contracts, CRs, key deliverables, systems, specs, milestones), `tension` (risks, blockers, legal/commercial/technical disputes), `event` (key milestones/meetings/venues).\n\n");
    s.push_str("## Allowed Relation Types\n");
    s.push_str("`belongs_to`, `owns_workstream`, `role_in` (set `role`), `participates_in`, `interacts_with`, `client_of`, `partner_of`, `competes_with`, `delivers`, `blocks`, `depends_on`, `conflicts_with`, `mitigates`, `affects`.\n\n");
    s.push_str("## Strict Grounding & Reuse Rules\n");
    s.push_str("1. REUSE existing entity IDs from the Canonical Entity Catalog whenever referring to the same org/project/person/deliverable/tension.\n");
    s.push_str("2. For NEW entities, use IDs like `ent:org:<slug>`, `ent:workstream:<slug>`, `ent:person:<slug>`, `ent:deliverable:<slug>`, `ent:tension:<slug>`, `ent:event:<slug>` (lowercase ASCII or CJK slug).\n");
    s.push_str("3. EVERY entity, relation, and merge MUST include `evidence_artifact` (exact artifact ID from below) and `evidence_quote` (an EXACT verbatim snippet of 8-100 characters copied directly from that artifact's text). Unverified quotes are rejected.\n");
    s.push_str("4. NEVER attach generic technical terms (`FMS`, `Scheduler`, `API`, `SDK`, `Platform`, `Security`, `AI`) as aliases.\n");
    s.push_str("5. If two existing entities in the catalog clearly refer to the exact same person or organization based on explicit evidence in the artifacts (e.g., bilingual name `中文名(English)` or email), propose a merge in `merges`.\n");
    s.push_str("6. Return STRICT JSON ONLY matching:\n");
    s.push_str("{\"pack_key\":\"...\",\"entities\":[{\"id\":\"...\",\"kind\":\"...\",\"name\":\"...\",\"summary\":\"...\",\"aliases\":[],\"evidence_artifact\":\"...\",\"evidence_quote\":\"...\"}],\"relations\":[{\"src\":\"...\",\"dst\":\"...\",\"rel\":\"...\",\"role\":null,\"status\":null,\"note\":null,\"evidence_artifact\":\"...\",\"evidence_quote\":\"...\"}],\"merges\":[{\"alias_id\":\"...\",\"canonical_id\":\"...\",\"reason\":\"...\",\"evidence_artifact\":\"...\",\"evidence_quote\":\"...\"}]}\n\n");

    s.push_str(&format!(
        "## Pack Context\n- pack_key: `{pack_key}`\n- label: {label}\n- domain: `{domain}`\n- primary_entity_id: `{}`\n\n",
        primary_eid.unwrap_or("(none)")
    ));

    s.push_str("## Canonical Entity Catalog (REUSE these IDs)\n");
    for h in hints {
        if h.aliases.is_empty() {
            s.push_str(&format!("- `{}` [{}] {}\n", h.id, h.kind, h.name));
        } else {
            let al: Vec<&str> = h.aliases.iter().take(4).map(String::as_str).collect();
            s.push_str(&format!(
                "- `{}` [{}] {} (aliases: {})\n",
                h.id,
                h.kind,
                h.name,
                al.join(", ")
            ));
        }
    }
    s.push_str("\n## Source Artifacts\n");
    for a in artifacts {
        s.push_str(&format!(
            "\n### ARTIFACT `{}` (kind={}, entity={}, title={})\n{}\n",
            a.id,
            a.kind,
            a.entity_id.as_deref().unwrap_or("none"),
            a.title,
            a.excerpt
        ));
    }
    s
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    (end >= start).then_some(&raw[start..=end])
}

fn load_verifiable_artifact(
    tx: &rusqlite::Transaction<'_>,
    cache: &mut HashMap<String, Option<(String, String, i64)>>,
    artifact_id: &str,
) -> Result<Option<(String, String, i64)>, StoreError> {
    if artifact_id.is_empty() {
        return Ok(None);
    }
    if let Some(hit) = cache.get(artifact_id) {
        return Ok(hit.clone());
    }
    let meta: Option<(String, String, String, String, String, i64)> = tx
        .query_row(
            "SELECT kind, domain, sensitivity, title, summary, mtime
             FROM artifacts WHERE id=?1 AND lifecycle='canonical'",
            [artifact_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((kind, domain, sensitivity, title, summary, mtime)) = meta else {
        cache.insert(artifact_id.to_owned(), None);
        return Ok(None);
    };
    if sensitivity == "private_self" || kind == "feishu_dm" || is_private_domain(&domain) {
        cache.insert(artifact_id.to_owned(), None);
        return Ok(None);
    }
    let mut stmt = tx.prepare(
        "SELECT heading, raw_text FROM chunks WHERE artifact_id=?1 ORDER BY ordinal ASC",
    )?;
    let mut full = format!("{title}\n{summary}\n");
    for row in stmt.query_map([artifact_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (h, t) = row?;
        full.push_str(&h);
        full.push('\n');
        full.push_str(&t);
        full.push('\n');
    }
    let val = Some((domain, full, mtime));
    cache.insert(artifact_id.to_owned(), val.clone());
    Ok(val)
}

fn is_target_marked_noise(
    tx: &rusqlite::Transaction<'_>,
    target_key: &str,
) -> Result<bool, StoreError> {
    if target_key.is_empty() {
        return Ok(false);
    }
    let hit: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM human_overrides WHERE target_key=?1 AND verdict='noise')",
        [target_key],
        |r| r.get(0),
    )?;
    Ok(hit)
}

struct EntityResolutionIndex {
    by_id: HashMap<String, String>,
    by_kind_name: HashMap<(String, String), String>,
    by_name: HashMap<String, String>,
}

fn load_entity_resolution_index(
    tx: &rusqlite::Transaction<'_>,
) -> Result<EntityResolutionIndex, StoreError> {
    let mut idx = EntityResolutionIndex {
        by_id: HashMap::new(),
        by_kind_name: HashMap::new(),
        by_name: HashMap::new(),
    };
    let mut stmt = tx.prepare(
        "SELECT id, kind, name, aliases_json FROM entities
         ORDER BY CASE WHEN id='ent:person:owner' THEN 0 ELSE 1 END, id ASC",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })? {
        let (id, kind, name, aliases_json) = row?;
        idx.by_id.insert(id.clone(), id.clone());
        let nl = name.trim().to_ascii_lowercase();
        if !nl.is_empty() {
            idx.by_kind_name
                .entry((kind.clone(), nl.clone()))
                .or_insert_with(|| id.clone());
            idx.by_name.entry(nl).or_insert_with(|| id.clone());
        }
        if kind == "person" {
            for pk in person_lookup_keys(&name) {
                idx.by_kind_name
                    .entry((kind.clone(), pk.clone()))
                    .or_insert_with(|| id.clone());
                idx.by_name.entry(pk).or_insert_with(|| id.clone());
            }
        }
        let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
        for a in aliases {
            let al = a.trim().to_ascii_lowercase();
            if al.chars().count() >= 2 && !GENERIC_BLOCKED_ALIASES.contains(&al.as_str()) {
                idx.by_kind_name
                    .entry((kind.clone(), al.clone()))
                    .or_insert_with(|| id.clone());
                if kind == "person" {
                    for pk in person_lookup_keys(&a) {
                        idx.by_kind_name
                            .entry((kind.clone(), pk))
                            .or_insert_with(|| id.clone());
                    }
                }
            }
        }
    }
    let has_merges: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='entity_merges')",
        [],
        |r| r.get(0),
    )?;
    if has_merges {
        let mut mstmt = tx.prepare("SELECT alias_id, canonical_id FROM entity_merges")?;
        for row in mstmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (a, c) = row?;
            idx.by_id.insert(a, c);
        }
    }
    Ok(idx)
}

fn resolve_or_upsert_l3_entity(
    tx: &rusqlite::Transaction<'_>,
    index: &mut EntityResolutionIndex,
    prop: &L3EntityProposal,
    kind: &str,
    domain: &str,
    mtime: i64,
    report: &mut L3ApplyReport,
) -> Result<String, StoreError> {
    let raw_id = prop.id.trim();
    let name = prop.name.trim();
    let nl = name.to_ascii_lowercase();

    let existing = if let Some(id) = index.by_id.get(raw_id) {
        Some(id.clone())
    } else if kind == "person" {
        person_lookup_keys(name)
            .into_iter()
            .find_map(|k| index.by_kind_name.get(&(kind.to_owned(), k)).cloned())
            .or_else(|| {
                prop.aliases.iter().find_map(|a| {
                    person_lookup_keys(a)
                        .into_iter()
                        .find_map(|k| index.by_kind_name.get(&(kind.to_owned(), k)).cloned())
                })
            })
    } else {
        index
            .by_kind_name
            .get(&(kind.to_owned(), nl.clone()))
            .cloned()
    };

    let clean_aliases: Vec<String> = prop
        .aliases
        .iter()
        .map(|a| a.trim())
        .filter(|a| {
            !a.is_empty()
                && a.chars().count() <= 64
                && !GENERIC_BLOCKED_ALIASES.contains(&a.to_ascii_lowercase().as_str())
                && a.to_ascii_lowercase() != nl
        })
        .map(str::to_owned)
        .collect();

    if let Some(eid) = existing {
        // Enrich summary (if empty) and merge clean aliases without clobbering human data.
        let cur: Option<(String, String)> = tx
            .query_row(
                "SELECT summary, aliases_json FROM entities WHERE id=?1",
                [&eid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((cur_summary, cur_aliases_json)) = cur {
            let mut merged_aliases: Vec<String> =
                serde_json::from_str(&cur_aliases_json).unwrap_or_default();
            let mut seen: HashSet<String> = merged_aliases
                .iter()
                .map(|a| a.trim().to_ascii_lowercase())
                .collect();
            seen.insert(nl.clone());
            let mut changed = false;
            for a in clean_aliases {
                if seen.insert(a.to_ascii_lowercase()) {
                    merged_aliases.push(a);
                    changed = true;
                }
            }
            let is_generic_summary = cur_summary.trim().is_empty()
                || cur_summary.trim().starts_with("协作者（");
            let new_summary = if is_generic_summary && !prop.summary.trim().is_empty() {
                changed = true;
                prop.summary.trim().chars().take(280).collect()
            } else {
                cur_summary
            };
            if changed {
                let json = serde_json::to_string(&merged_aliases).unwrap_or_else(|_| "[]".into());
                tx.execute(
                    "UPDATE entities SET summary=?1, aliases_json=?2, updated_at=?3 WHERE id=?4",
                    params![new_summary, json, format_epoch_date(mtime), eid],
                )?;
                report.entities_updated += 1;
            }
        }
        return Ok(eid);
    }

    let target_id = canonicalize_new_entity_id(raw_id, kind, name);
    let summary: String = prop.summary.trim().chars().take(280).collect();
    let aliases_json = serde_json::to_string(&clean_aliases).unwrap_or_else(|_| "[]".into());
    tx.execute(
        "INSERT OR IGNORE INTO entities(id, kind, domain, name, summary, aliases_json, updated_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            target_id,
            kind,
            domain,
            name,
            summary,
            aliases_json,
            format_epoch_date(mtime)
        ],
    )?;
    index.by_id.insert(target_id.clone(), target_id.clone());
    if !raw_id.is_empty() {
        index.by_id.insert(raw_id.to_owned(), target_id.clone());
    }
    index
        .by_kind_name
        .insert((kind.to_owned(), nl.clone()), target_id.clone());
    index.by_name.entry(nl).or_insert_with(|| target_id.clone());
    report.entities_created += 1;
    Ok(target_id)
}

fn canonicalize_new_entity_id(raw_id: &str, kind: &str, name: &str) -> String {
    let prefix = match kind {
        "org" => "ent:org:",
        "program" => "ent:program:",
        "project" => "ent:proj:",
        "workstream" => "ent:workstream:",
        "person" => "ent:person:",
        "deliverable" => "ent:deliverable:",
        "tension" => "ent:tension:",
        "event" => "ent:event:",
        _ => "ent:misc:",
    };
    if raw_id.starts_with("ent:") && raw_id.len() <= 96 && !raw_id.contains(char::is_whitespace) {
        return raw_id.to_lowercase();
    }
    let slug = slugify(name);
    if !slug.is_empty() {
        return format!("{prefix}{}", slug.chars().take(56).collect::<String>());
    }
    let mut h = Sha256::new();
    h.update(kind.as_bytes());
    h.update(b":");
    h.update(name.as_bytes());
    format!("{prefix}{}", &hex::encode(h.finalize())[..12])
}

fn resolve_endpoint_id(
    tx: &rusqlite::Transaction<'_>,
    id_remap: &HashMap<String, String>,
    index: &EntityResolutionIndex,
    raw: &str,
) -> Result<Option<String>, StoreError> {
    let key = raw.trim();
    if key.is_empty() {
        return Ok(None);
    }
    if let Some(mapped) = id_remap.get(key) {
        return Ok(Some(mapped.clone()));
    }
    if let Some(found) = index.by_id.get(key) {
        return Ok(Some(found.clone()));
    }
    let low = key.to_ascii_lowercase();
    if let Some(found) = index.by_id.get(&low) {
        return Ok(Some(found.clone()));
    }
    if let Some(found) = index.by_name.get(&low) {
        return Ok(Some(found.clone()));
    }
    let exists: Option<String> = tx
        .query_row("SELECT id FROM entities WHERE id=?1", [key], |r| r.get(0))
        .optional()?;
    Ok(exists)
}

fn format_epoch_date(mtime: i64) -> String {
    if mtime <= 0 {
        return String::new();
    }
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
