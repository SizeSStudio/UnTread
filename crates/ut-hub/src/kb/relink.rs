//! Deterministic, idempotent backfill relinking of unattributed canonical KB artifacts
//! (`ut kb ontology --relink`).
//!
//! Uses the exact same [`ProjectIndex::resolve_parts`] attribution engine as live source ingestion
//! (`kb_writer`), updates `artifacts`, `chunks`, and `events` atomically in a single transaction,
//! follows `entity_merges` redirects, and strictly preserves `private_self` / `personal:*`
//! isolation invariants.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use ut_kb::{ReadPool, Store};

use crate::sources::kb_writer::{ProjectIndex, ProjectRef, upsert_project_entity};

const MAX_CHUNK_EXCERPT_CHARS: usize = 2400;

/// Options controlling `ut kb ontology --relink`.
#[derive(Debug, Clone, Default)]
pub struct RelinkOptions {
    pub dry_run: bool,
    pub force: bool,
    pub mounts: Vec<String>,
}

/// Aggregate attribution rate snapshot.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AttributionRate {
    pub total: u64,
    pub linked: u64,
    pub rate_pct: f64,
}

impl AttributionRate {
    fn from_counts(total: u64, linked: u64) -> Self {
        let rate_pct = if total == 0 {
            0.0
        } else {
            ((linked as f64 / total as f64) * 1000.0).round() / 10.0
        };
        Self {
            total,
            linked,
            rate_pct,
        }
    }
}

/// Per-mount attribution rate before/after relink.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MountRelinkStats {
    pub mount_id: String,
    pub total: u64,
    pub linked_before: u64,
    pub linked_after: u64,
    pub newly_linked: u64,
    pub rate_before_pct: f64,
    pub rate_after_pct: f64,
}

/// Per-target-project match distribution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectRelinkCount {
    pub entity_id: String,
    pub slug: String,
    pub name: String,
    pub matched: u64,
}

/// Machine-readable report emitted by `ut kb ontology --relink --json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RelinkReport {
    pub kb_db: String,
    pub dry_run: bool,
    pub force: bool,
    pub projects_loaded: usize,
    pub scanned: u64,
    pub matched: u64,
    pub updated_artifacts: u64,
    pub updated_chunks: u64,
    pub updated_events: u64,
    pub skipped_private: u64,
    pub unmatched: u64,
    pub overall_before: AttributionRate,
    pub overall_after: AttributionRate,
    pub by_mount: Vec<MountRelinkStats>,
    pub by_project: Vec<ProjectRelinkCount>,
}

#[derive(Debug)]
struct CandidateArtifact {
    id: String,
    kind: String,
    domain: String,
    entity_id: Option<String>,
    mount_id: String,
    uri: String,
    title: String,
    summary: String,
}

#[derive(Debug)]
struct PlannedUpdate {
    artifact_id: String,
    new_entity_id: String,
    new_domain: String,
    project_ref: ProjectRef,
    should_upsert_entity: bool,
}

/// Scans canonical unattributed (or all eligible when `opts.force`) artifacts in `kb_db`,
/// resolves them via `projects`, and updates `artifacts`, `chunks`, and `events` in one
/// transaction (or computes an exact read-only preview when `opts.dry_run` is true).
pub fn relink_unattributed(
    kb_db: &Path,
    projects: &ProjectIndex,
    opts: &RelinkOptions,
) -> Result<RelinkReport, String> {
    if !kb_db.is_file() {
        return Err(format!("KB database not found: {}", kb_db.display()));
    }

    if opts.dry_run {
        let pool = ReadPool::open(kb_db).map_err(|e| format!("opening {}: {e}", kb_db.display()))?;
        let conn = pool
            .connection()
            .map_err(|e| format!("connecting to {}: {e}", kb_db.display()))?;
        plan_and_report(&conn, kb_db, projects, opts).map(|(report, _)| report)
    } else {
        let store = Store::open(kb_db).map_err(|e| format!("opening {}: {e}", kb_db.display()))?;
        let now_ms = crate::store::now_ms();
        store
            .transaction(|tx| {
                let (mut report, updates) = plan_and_report(tx, kb_db, projects, opts)
                    .map_err(ut_kb::StoreError::Invalid)?;

                let mut upserted_entities = std::collections::HashSet::new();
                for upd in &updates {
                    if upd.should_upsert_entity && upserted_entities.insert(upd.new_entity_id.clone())
                    {
                        upsert_project_entity(tx, &upd.project_ref, now_ms)?;
                    }
                    let art_rows = tx.execute(
                        "UPDATE artifacts SET entity_id = ?1, domain = ?2
                         WHERE id = ?3 AND (COALESCE(entity_id, '') != ?1 OR domain != ?2)",
                        params![upd.new_entity_id, upd.new_domain, upd.artifact_id],
                    )?;
                    report.updated_artifacts += art_rows as u64;

                    let chunk_rows = tx.execute(
                        "UPDATE chunks SET entity_id = ?1, domain = ?2
                         WHERE artifact_id = ?3 AND (COALESCE(entity_id, '') != ?1 OR domain != ?2)",
                        params![upd.new_entity_id, upd.new_domain, upd.artifact_id],
                    )?;
                    report.updated_chunks += chunk_rows as u64;

                    let event_rows = tx.execute(
                        "UPDATE events SET entity_id = ?1, domain = ?2
                         WHERE artifact_id = ?3 AND (COALESCE(entity_id, '') != ?1 OR domain != ?2)",
                        params![upd.new_entity_id, upd.new_domain, upd.artifact_id],
                    )?;
                    report.updated_events += event_rows as u64;
                }
                Ok(report)
            })
            .map_err(|e| format!("relink transaction failed: {e}"))
    }
}

fn plan_and_report(
    conn: &Connection,
    kb_db: &Path,
    projects: &ProjectIndex,
    opts: &RelinkOptions,
) -> Result<(RelinkReport, Vec<PlannedUpdate>), String> {
    let mount_counts_before = load_mount_attribution_counts(conn)?;
    let merges = load_entity_merges(conn)?;
    let entity_names = load_entity_names(conn)?;
    let candidates = load_candidates(conn, opts)?;

    let mut report = RelinkReport {
        kb_db: kb_db.display().to_string(),
        dry_run: opts.dry_run,
        force: opts.force,
        projects_loaded: projects.projects.len(),
        ..Default::default()
    };

    let mut chunk_stmt = conn
        .prepare(
            "SELECT raw_text FROM chunks WHERE artifact_id = ?1 ORDER BY ordinal ASC LIMIT 2",
        )
        .map_err(|e| format!("preparing chunk query: {e}"))?;

    let mut updates = Vec::new();
    let mut newly_linked_by_mount: HashMap<String, u64> = HashMap::new();
    let mut by_project: BTreeMap<String, (String, String, u64)> = BTreeMap::new();

    for cand in candidates {
        if is_private_or_dm(&cand.domain, &cand.kind) {
            report.skipped_private += 1;
            continue;
        }
        report.scanned += 1;

        let hint = extract_uri_or_id_hint(&cand.id, &cand.uri, &cand.kind);
        let mut matched_proj =
            projects.resolve_parts(hint.as_deref(), &cand.title, &cand.summary);
        if matched_proj.is_none() {
            let chunk_excerpt = load_chunk_excerpt(&mut chunk_stmt, &cand.id)?;
            if !chunk_excerpt.is_empty() {
                matched_proj =
                    projects.resolve_parts(hint.as_deref(), &cand.title, &chunk_excerpt);
            }
        }

        let Some(proj) = matched_proj else {
            report.unmatched += 1;
            continue;
        };

        let raw_entity_id = proj.kb_entity_id();
        let resolved_entity_id = follow_merges(&merges, &raw_entity_id).to_owned();
        let should_upsert_entity = resolved_entity_id == raw_entity_id;
        let new_domain = refine_work_domain(&cand.domain, &proj.slug, opts.force);

        let cur_ent = cand.entity_id.as_deref().unwrap_or("");
        if cur_ent == resolved_entity_id && cand.domain == new_domain {
            continue;
        }

        let was_linked = !cur_ent.is_empty();
        report.matched += 1;
        if !was_linked {
            *newly_linked_by_mount
                .entry(cand.mount_id.clone())
                .or_insert(0) += 1;
        }
        let display_name = entity_names
            .get(&resolved_entity_id)
            .cloned()
            .unwrap_or_else(|| proj.name.clone());
        by_project
            .entry(resolved_entity_id.clone())
            .and_modify(|(_, _, c)| *c += 1)
            .or_insert_with(|| (proj.slug.clone(), display_name.clone(), 1));

        updates.push(PlannedUpdate {
            artifact_id: cand.id,
            new_entity_id: resolved_entity_id,
            new_domain,
            project_ref: proj.clone(),
            should_upsert_entity,
        });
    }

    let mut total_all = 0u64;
    let mut linked_before_all = 0u64;
    let mut linked_after_all = 0u64;
    let mut mount_stats = Vec::new();
    for (mount_id, (total, linked_before)) in mount_counts_before {
        let newly = newly_linked_by_mount.get(&mount_id).copied().unwrap_or(0);
        let linked_after = (linked_before + newly).min(total);
        total_all += total;
        linked_before_all += linked_before;
        linked_after_all += linked_after;
        let before_rate = AttributionRate::from_counts(total, linked_before);
        let after_rate = AttributionRate::from_counts(total, linked_after);
        mount_stats.push(MountRelinkStats {
            mount_id,
            total,
            linked_before,
            linked_after,
            newly_linked: newly,
            rate_before_pct: before_rate.rate_pct,
            rate_after_pct: after_rate.rate_pct,
        });
    }
    mount_stats.sort_by(|a, b| {
        b.newly_linked
            .cmp(&a.newly_linked)
            .then_with(|| b.total.cmp(&a.total))
            .then_with(|| a.mount_id.cmp(&b.mount_id))
    });

    let mut project_counts: Vec<ProjectRelinkCount> = by_project
        .into_iter()
        .map(|(entity_id, (slug, name, matched))| ProjectRelinkCount {
            entity_id,
            slug,
            name,
            matched,
        })
        .collect();
    project_counts.sort_by(|a, b| {
        b.matched
            .cmp(&a.matched)
            .then_with(|| a.entity_id.cmp(&b.entity_id))
    });

    report.overall_before = AttributionRate::from_counts(total_all, linked_before_all);
    report.overall_after = AttributionRate::from_counts(total_all, linked_after_all);
    report.by_mount = mount_stats;
    report.by_project = project_counts;
    Ok((report, updates))
}

fn is_private_or_dm(domain: &str, kind: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    d == "self"
        || d == "study:personal"
        || d.starts_with("personal:")
        || d.starts_with("study:")
        || kind.eq_ignore_ascii_case("feishu_dm")
}

/// Refines generic work domains (`work`, `work:main`, `work:inbox`, `work:session_turn`, `work:local`)
/// to `work:project:<slug>`, while leaving personal/study domains untouched.
fn refine_work_domain(current: &str, slug: &str, force: bool) -> String {
    let d = current.trim();
    if d.eq_ignore_ascii_case("work")
        || d.eq_ignore_ascii_case("work:main")
        || d.eq_ignore_ascii_case("work:inbox")
        || d.eq_ignore_ascii_case("work:session_turn")
        || d.eq_ignore_ascii_case("work:local")
        || d.eq_ignore_ascii_case("work:unassigned")
        || (force && d.starts_with("work:project:"))
    {
        format!("work:project:{slug}")
    } else {
        d.to_owned()
    }
}

/// Extracts `owner/repo` hints from GitHub/GitLab URLs or `github:*`/`gitlab:*` artifact IDs.
fn extract_uri_or_id_hint(id: &str, uri: &str, kind: &str) -> Option<String> {
    for prefix in [
        "github:pr:",
        "github:issue:",
        "github:commit:",
        "github:activity:",
        "gitlab:mr:",
        "gitlab:issue:",
        "gitlab:commit:",
        "gitlab:activity:",
    ] {
        if let Some(rest) = id.strip_prefix(prefix) {
            let repo = rest
                .split(['#', '!', '@'])
                .next()
                .map(str::trim)
                .unwrap_or("");
            if repo.contains('/') && !repo.chars().any(char::is_whitespace) {
                return Some(repo.to_owned());
            }
        }
    }
    if matches!(kind, "git_pr" | "git_issue" | "git_activity" | "git_commit")
        && let Ok(parsed) = url::Url::parse(uri)
    {
        let segs: Vec<&str> = parsed
            .path_segments()
            .map(|it| it.filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        if let Some(pos) = segs
            .iter()
            .position(|s| matches!(*s, "pull" | "issues" | "commit" | "commits" | "-"))
            && pos >= 2
        {
            return Some(segs[..pos].join("/"));
        }
    }
    None
}

fn load_mount_attribution_counts(
    conn: &Connection,
) -> Result<BTreeMap<String, (u64, u64)>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT mount_id,
                    COUNT(*),
                    SUM(CASE WHEN entity_id IS NOT NULL AND entity_id != '' THEN 1 ELSE 0 END)
             FROM artifacts
             WHERE lifecycle = 'canonical'
             GROUP BY mount_id",
        )
        .map_err(|e| format!("querying mount stats: {e}"))?;
    let mut out = BTreeMap::new();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?.max(0) as u64,
                r.get::<_, Option<i64>>(2)?.unwrap_or(0).max(0) as u64,
            ))
        })
        .map_err(|e| format!("iterating mount stats: {e}"))?;
    for row in rows {
        let (m, tot, lnk) = row.map_err(|e| format!("reading mount stat row: {e}"))?;
        out.insert(m, (tot, lnk));
    }
    Ok(out)
}

fn load_candidates(
    conn: &Connection,
    opts: &RelinkOptions,
) -> Result<Vec<CandidateArtifact>, String> {
    let filter_ent = if opts.force {
        "1=1"
    } else {
        "(entity_id IS NULL OR entity_id = '')"
    };
    let sql = format!(
        "SELECT id, kind, domain, entity_id, mount_id, uri, title, summary
         FROM artifacts
         WHERE lifecycle = 'canonical'
           AND {filter_ent}
         ORDER BY mtime DESC, id ASC"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("preparing candidate query: {e}"))?;
    let mut rows = stmt
        .query_map([], |r| {
            Ok(CandidateArtifact {
                id: r.get(0)?,
                kind: r.get(1)?,
                domain: r.get(2)?,
                entity_id: r.get(3)?,
                mount_id: r.get(4)?,
                uri: r.get(5)?,
                title: r.get(6)?,
                summary: r.get(7)?,
            })
        })
        .map_err(|e| format!("querying candidates: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("reading candidate row: {e}"))?;

    if !opts.mounts.is_empty() {
        rows.retain(|r| opts.mounts.iter().any(|m| m == &r.mount_id));
    }
    Ok(rows)
}

fn load_chunk_excerpt(
    stmt: &mut rusqlite::Statement<'_>,
    artifact_id: &str,
) -> Result<String, String> {
    let parts = stmt
        .query_map([artifact_id], |r| r.get::<_, String>(0))
        .map_err(|e| format!("querying chunk excerpt: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("reading chunk excerpt: {e}"))?;
    let mut out = String::new();
    for p in parts {
        if out.chars().count() >= MAX_CHUNK_EXCERPT_CHARS {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(p.trim());
    }
    Ok(out.chars().take(MAX_CHUNK_EXCERPT_CHARS).collect())
}

fn load_entity_merges(conn: &Connection) -> Result<HashMap<String, String>, String> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='entity_merges')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("checking entity_merges: {e}"))?;
    if !exists {
        return Ok(HashMap::new());
    }
    let mut stmt = conn
        .prepare("SELECT alias_id, canonical_id FROM entity_merges")
        .map_err(|e| format!("reading entity_merges: {e}"))?;
    let mut out = HashMap::new();
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| format!("iterating entity_merges: {e}"))?;
    for row in rows {
        let (a, c) = row.map_err(|e| format!("decoding entity_merge: {e}"))?;
        out.insert(a, c);
    }
    Ok(out)
}

fn load_entity_names(conn: &Connection) -> Result<HashMap<String, String>, String> {
    let mut stmt = conn
        .prepare("SELECT id, name FROM entities")
        .map_err(|e| format!("reading entities: {e}"))?;
    let mut out = HashMap::new();
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| format!("iterating entities: {e}"))?;
    for row in rows {
        let (id, name) = row.map_err(|e| format!("decoding entity name: {e}"))?;
        out.insert(id, name);
    }
    Ok(out)
}

fn follow_merges<'a>(merges: &'a HashMap<String, String>, id: &'a str) -> &'a str {
    let mut cur = id;
    for _ in 0..8 {
        match merges.get(cur) {
            Some(next) if next != cur => cur = next.as_str(),
            _ => break,
        }
    }
    cur
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::project::{ProjectAliasEntry, ProjectAliasesConfig};

    fn seed_kb_for_relink() -> (tempfile::TempDir, std::path::PathBuf, ProjectIndex) {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&db).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle) VALUES
                       ('art:mail:1','feishu_mail','external_source','work:main',NULL,'source:feishu_mail','mail://1','Analytics_POF daily report','POF report',1765000100,'standard','canonical'),
                       ('art:chat:1','feishu_chat','external_source','work:main',NULL,'source:feishu_chat','chat://1','[Harbor South Sync] Alice: ready','ready',1765000200,'standard','canonical'),
                       ('art:sess:1','local_session','external_source','work:main',NULL,'source:local_session','source://sess/1','[orca] session','summary',1765000300,'private_self','canonical'),
                       ('art:pers:1','feishu_mail','external_source','personal:mail',NULL,'source:feishu_mail','mail://p1','Harbor South dinner','dinner',1765000400,'private_self','canonical'),
                       ('art:dm:1','feishu_dm','external_source','work:main',NULL,'source:feishu_dm','dm://1','POF private chat','private',1765000500,'private_self','canonical'),
                       ('art:keep:1','feishu_mail','external_source','work:project:existing','ent:proj:existing','source:feishu_mail','mail://k1','Analytics_POF already linked','keep',1765000600,'standard','canonical');
                     INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                       ('art:mail:1','work:main',NULL,0,'Mail','POF details',10),
                       ('art:chat:1','work:main',NULL,0,'Chat','Harbor South details',10),
                       ('art:sess:1','work:main',NULL,0,'Session','Working on DOCK-ALPHA deployment',10),
                       ('art:pers:1','personal:mail',NULL,0,'Personal','Harbor South personal note',10);
                     INSERT INTO events(event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity) VALUES
                       ('src:art:mail:1','feishu_mail','work:main',NULL,'2026-12-20','m','s','art:mail:1','standard'),
                       ('src:art:chat:1','feishu_chat','work:main',NULL,'2026-12-20','m','s','art:chat:1','standard'),
                       ('src:art:sess:1','local_session','work:main',NULL,'2026-12-20','m','s','art:sess:1','private_self');",
                )?;
                Ok(())
            })
            .unwrap();

        let mut idx = ProjectIndex::default();
        idx.merge_aliases_config(&ProjectAliasesConfig {
            version: 1,
            projects: vec![
                ProjectAliasEntry {
                    slug: "port-pof".into(),
                    entity_id: None,
                    name: Some("Port POF".into()),
                    aliases: vec!["POF".into()],
                    channels: vec![],
                    repos: vec![],
                },
                ProjectAliasEntry {
                    slug: "harbor-south".into(),
                    entity_id: None,
                    name: Some("Harbor South".into()),
                    aliases: vec!["Harbor South".into()],
                    channels: vec!["Harbor South Sync".into()],
                    repos: vec![],
                },
                ProjectAliasEntry {
                    slug: "dock-alpha".into(),
                    entity_id: None,
                    name: Some("Dock Alpha".into()),
                    aliases: vec!["DOCK-ALPHA".into()],
                    channels: vec![],
                    repos: vec![],
                },
            ],
        });
        (dir, db, idx)
    }

    #[test]
    fn relink_dry_run_apply_idempotency_and_privacy_isolation() {
        let (_dir, db, idx) = seed_kb_for_relink();

        // 1. Dry-run previews 3 matches without modifying DB.
        let dry = relink_unattributed(
            &db,
            &idx,
            &RelinkOptions {
                dry_run: true,
                force: false,
                mounts: vec![],
            },
        )
        .unwrap();
        assert_eq!(dry.matched, 3);
        assert_eq!(dry.skipped_private, 2); // personal:mail + feishu_dm
        assert_eq!(dry.updated_artifacts, 0);
        assert_eq!(dry.overall_before.linked, 1);
        assert_eq!(dry.overall_after.linked, 4);

        // 2. Live apply updates artifacts, chunks, events atomically while preserving private_self.
        let live = relink_unattributed(&db, &idx, &RelinkOptions::default()).unwrap();
        assert_eq!(live.matched, 3);
        assert_eq!(live.updated_artifacts, 3);
        assert_eq!(live.updated_chunks, 3);
        assert_eq!(live.updated_events, 3);

        let conn = ReadPool::open(&db).unwrap().connection().unwrap();
        let row = |id: &str| -> (Option<String>, String, String) {
            conn.query_row(
                "SELECT entity_id, domain, sensitivity FROM artifacts WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
        };
        assert_eq!(
            row("art:mail:1"),
            (
                Some("ent:proj:port-pof".into()),
                "work:project:port-pof".into(),
                "standard".into()
            )
        );
        assert_eq!(
            row("art:chat:1"),
            (
                Some("ent:proj:harbor-south".into()),
                "work:project:harbor-south".into(),
                "standard".into()
            )
        );
        // Local session keeps private_self sensitivity untouched!
        assert_eq!(
            row("art:sess:1"),
            (
                Some("ent:proj:dock-alpha".into()),
                "work:project:dock-alpha".into(),
                "private_self".into()
            )
        );
        // Personal mail & DM stay completely untouched!
        assert_eq!(
            row("art:pers:1"),
            (None, "personal:mail".into(), "private_self".into())
        );
        assert_eq!(
            row("art:dm:1"),
            (None, "work:main".into(), "private_self".into())
        );
        // Existing attribution preserved without --force.
        assert_eq!(
            row("art:keep:1"),
            (
                Some("ent:proj:existing".into()),
                "work:project:existing".into(),
                "standard".into()
            )
        );

        // Chunks and events stayed in sync.
        let chunk_ent: String = conn
            .query_row(
                "SELECT entity_id FROM chunks WHERE artifact_id='art:mail:1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(chunk_ent, "ent:proj:port-pof");
        let ev_ent: String = conn
            .query_row(
                "SELECT entity_id FROM events WHERE artifact_id='art:chat:1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ev_ent, "ent:proj:harbor-south");

        // 3. Second run is strictly idempotent (0 updates).
        drop(conn);
        let second = relink_unattributed(&db, &idx, &RelinkOptions::default()).unwrap();
        assert_eq!(second.matched, 0);
        assert_eq!(second.updated_artifacts, 0);
        assert_eq!(second.updated_chunks, 0);
        assert_eq!(second.updated_events, 0);
    }
}
