//! Historical project events and calm status snapshots from the native KB (`ut-kb.sqlite`).
//!
//! Read-only (OS-level read-only open) and work-only: an event or status snapshot is considered only
//! when its domain is `work:*` and its sensitivity is not `private_self`, the same rule as
//! `KbScope::WorkOnly`. Personal, study, self and birth/chart material can never reach a project
//! dossier through here. Events the hub itself synced into the KB (`hub:project_events:*` or
//! `ingest:hub:project_events:*`) are skipped: the hub already has them.
//!
//! SDLC scorecards (`kind = 'sdlc_item'`) are excluded from the chronological timeline so they do
//! not flood it, and are instead surfaced calmly through [`project_status_snapshots`].

use std::collections::HashSet;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::sources::digest;

/// Latest state snapshot for a project (e.g. SDLC / Jira / Site-Ops status), separated from
/// chronological timeline events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectStatusSnapshot {
    pub id: String,
    pub label: String,
    pub summary: String,
    pub source: String,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

/// Rows scanned per call, before parsing and dedup (a project with years of history stays cheap).
const SCAN_FACTOR: u32 = 4;
/// Prefix of events `sync_project_events_into_kb` copied from `ut.db`.
const HUB_SYNCED_PREFIX: &str = "hub:project_events:";
/// Artifact id prefix for hub project events mirrored into the KB.
const HUB_INGESTED_ARTIFACT_PREFIX: &str = "ingest:hub:project_events:";
const MAX_SUMMARY_CHARS: usize = 280;
const MAX_QUOTE_CHARS: usize = 1600;

/// One KB event, already filtered to the work scope and enriched with artifact digest/source info.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbEvent {
    /// `event_key`, or `id:<rowid>` when the row has none.
    pub key: String,
    pub kind: String,
    /// Unix ms.
    pub occurred_at: i64,
    pub title: String,
    pub summary: String,
    pub quote: Option<String>,
    pub source_path: Option<String>,
    pub source_url: Option<String>,
}

/// What a project is called, lowercased: its id, name, slug, folder name and `aliases`. A KB entity or
/// domain matching any of them belongs to the project; a summary mentioning a distinctive alias does too.
#[derive(Debug, Clone, Default)]
pub struct ProjectKeys {
    names: Vec<String>,
    /// Aliases distinctive enough to find in free text ([`distinctive`]).
    summary_aliases: Vec<String>,
}

/// An alias worth looking for in a summary: 4+ characters when all ASCII (`port`, `PRJ-9001`), 3+
/// otherwise (`码头甲`). Two-letter codes would light up half the KB.
fn distinctive(alias: &str) -> bool {
    let n = alias.chars().count();
    if alias.is_ascii() { n >= 4 } else { n >= 3 }
}

impl ProjectKeys {
    pub fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        Self::with_aliases(names, std::iter::empty())
    }

    /// [`ProjectKeys::new`] plus the project file's `aliases`.
    pub fn with_aliases<'a, 'b>(
        names: impl IntoIterator<Item = &'a str>,
        aliases: impl IntoIterator<Item = &'b str>,
    ) -> Self {
        let mut out: Vec<String> = Vec::new();
        let mut summary_aliases: Vec<String> = Vec::new();
        let add = |n: &str, out: &mut Vec<String>| {
            let n = n.trim().to_lowercase();
            // Too short to identify anything (a one-letter folder would match half the KB).
            if n.chars().count() >= 2 && !out.contains(&n) {
                out.push(n);
            }
        };
        for n in names {
            add(n, &mut out);
        }
        for a in aliases {
            add(a, &mut out);
            let a = a.trim().to_lowercase();
            if distinctive(&a) && !summary_aliases.contains(&a) {
                summary_aliases.push(a);
            }
        }
        Self {
            names: out,
            summary_aliases,
        }
    }

    fn summary_mentions(&self, summary: &str) -> bool {
        self.summary_aliases
            .iter()
            .any(|a| crate::config::project::mentions_alias(summary, a))
    }

    /// `work:project:<key>` and `work:<key>` for each key.
    fn domains(&self) -> Vec<String> {
        self.names
            .iter()
            .flat_map(|k| [format!("work:project:{k}"), format!("work:{k}")])
            .collect()
    }

    fn matches_entity(&self, id: &str, name: &str, aliases_json: &str) -> bool {
        let id = id.to_lowercase();
        let tail = id.rsplit(':').next().unwrap_or(&id).to_owned();
        let name = name.trim().to_lowercase();
        let aliases: Vec<String> = serde_json::from_str::<Vec<String>>(aliases_json)
            .unwrap_or_default()
            .into_iter()
            .map(|a| a.trim().to_lowercase())
            .collect();
        self.names
            .iter()
            .any(|k| *k == id || *k == tail || *k == name || aliases.contains(k))
    }
}

/// Unix ms from a KB `ts`: integer seconds or ms, RFC 3339, or a civil date / date-time (UTC).
pub fn parse_ts(ts: &str) -> Option<i64> {
    let ts = ts.trim();
    if ts.is_empty() {
        return None;
    }
    if let Ok(n) = ts.parse::<i64>() {
        return Some(if n.abs() < 100_000_000_000 {
            n * 1000
        } else {
            n
        });
    }
    if let Ok(t) = ts.parse::<jiff::Timestamp>() {
        return Some(t.as_millisecond());
    }
    let civil = ts.replace(' ', "T");
    if let Ok(dt) = civil.parse::<jiff::civil::DateTime>() {
        return jiff::tz::TimeZone::UTC
            .to_timestamp(dt)
            .ok()
            .map(|t| t.as_millisecond());
    }
    if let Ok(d) = ts.parse::<jiff::civil::Date>() {
        return jiff::tz::TimeZone::UTC
            .to_timestamp(d.to_datetime(jiff::civil::Time::midnight()))
            .ok()
            .map(|t| t.as_millisecond());
    }
    None
}

/// Newest work-scope KB events for the project, at most `limit`. A missing or unreadable KB is an
/// empty list: the timeline still has everything `ut.db` knows.
pub fn project_events(kb_db: &Path, keys: &ProjectKeys, limit: u32) -> Vec<KbEvent> {
    if keys.names.is_empty() || !kb_db.is_file() {
        return Vec::new();
    }
    match read(kb_db, keys, limit) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "reading project history from the KB failed");
            Vec::new()
        }
    }
}

/// Calm status snapshots (such as SDLC / ops board snapshots) for a project, read-only from the KB.
pub fn project_status_snapshots(
    kb_db: &Path,
    keys: &ProjectKeys,
    limit: u32,
) -> Vec<ProjectStatusSnapshot> {
    if keys.names.is_empty() || !kb_db.is_file() {
        return Vec::new();
    }
    match read_status_snapshots(kb_db, keys, limit) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "reading project status snapshots from the KB failed");
            Vec::new()
        }
    }
}

fn open_ro(kb_db: &Path) -> rusqlite::Result<Connection> {
    let c = Connection::open_with_flags(
        kb_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    c.busy_timeout(std::time::Duration::from_millis(500))?;
    Ok(c)
}

fn table_exists(c: &Connection, name: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )
}

fn column_exists(c: &Connection, table: &str, col: &str) -> rusqlite::Result<bool> {
    let mut stmt = c.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name.eq_ignore_ascii_case(col) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn matching_entities(c: &Connection, keys: &ProjectKeys) -> rusqlite::Result<Vec<String>> {
    let mut entities: Vec<String> = Vec::new();
    let ent_f = ut_kb::ScopePolicy::default().sql_filter(
        ut_kb::AccessScope::WorkOnly,
        ut_kb::ScopeTable::Entities,
        "e",
    );
    let mut stmt = c.prepare(&format!(
        "SELECT e.id, e.name, e.aliases_json FROM entities e WHERE {}",
        ent_f.sql
    ))?;
    let rows = stmt.query_map(params_from_iter(ent_f.params), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, name, aliases) = row?;
        if keys.matches_entity(&id, &name, &aliases) {
            entities.push(id);
        }
    }
    Ok(entities)
}

fn read_artifact_excerpt(c: &Connection, artifact_id: &str) -> String {
    let Ok(mut stmt) = c.prepare_cached(
        "SELECT raw_text FROM chunks WHERE artifact_id = ?1 ORDER BY ordinal ASC LIMIT 3",
    ) else {
        return String::new();
    };
    let Ok(rows) = stmt.query_map([artifact_id], |r| r.get::<_, String>(0)) else {
        return String::new();
    };
    let mut parts = Vec::new();
    for text in rows.flatten() {
        let t = text.trim();
        if !t.is_empty() {
            parts.push(t.to_owned());
        }
    }
    parts.join("\n\n")
}

fn resolve_source_links(
    kb_db: &Path,
    artifact_id: &str,
    domain: &str,
    kind: &str,
    mtime_secs: i64,
    title: &str,
    uri: &str,
) -> (Option<String>, Option<String>) {
    let uri = uri.trim();
    let source_url = if uri.starts_with("http://") || uri.starts_with("https://") {
        Some(uri.to_owned())
    } else {
        None
    };
    let local_uri = if !uri.is_empty()
        && source_url.is_none()
        && !uri.starts_with("source://")
        && Path::new(uri).is_file()
    {
        Some(uri.to_owned())
    } else {
        None
    };
    let source_path = local_uri.or_else(|| {
        let archived =
            digest::archive_file_path(kb_db, domain, kind, mtime_secs, artifact_id, title);
        archived
            .is_file()
            .then(|| archived.to_string_lossy().into_owned())
    });
    (source_path, source_url)
}

#[derive(Debug)]
struct ArtifactJoin {
    id: String,
    kind: String,
    domain: String,
    title: String,
    summary: String,
    uri: String,
    mtime: i64,
}

fn read(kb_db: &Path, keys: &ProjectKeys, limit: u32) -> rusqlite::Result<Vec<KbEvent>> {
    let c = open_ro(kb_db)?;
    let entities = matching_entities(&c, keys)?;
    let domains = keys.domains();
    if entities.is_empty() && domains.is_empty() && keys.summary_aliases.is_empty() {
        return Ok(Vec::new());
    }
    let has_artifacts =
        table_exists(&c, "artifacts")? && column_exists(&c, "events", "artifact_id")?;
    let has_chunks = has_artifacts && table_exists(&c, "chunks")?;

    let ent_marks = vec!["?"; entities.len().max(1)].join(",");
    let dom_marks = vec!["?"; domains.len().max(1)].join(",");
    // Summary hits are a cheap prefilter here; word edges are checked below in Rust.
    let alias_clause: String = keys
        .summary_aliases
        .iter()
        .map(|_| " OR instr(lower(e.summary), ?) > 0")
        .collect();
    let policy = ut_kb::ScopePolicy::default();
    let ev_f = policy.sql_filter(ut_kb::AccessScope::WorkOnly, ut_kb::ScopeTable::Events, "e");
    let mut sql_params: Vec<rusqlite::types::Value> = Vec::new();
    let sql = if has_artifacts {
        let cur_f = if column_exists(&c, "events", "source_version")?
            && column_exists(&c, "artifacts", "mount_id")?
        {
            ut_kb::search::event_filter_with_policy(
                &policy,
                ut_kb::AccessScope::WorkOnly,
                "e",
                false,
            )
        } else if column_exists(&c, "artifacts", "mount_id")? {
            let mut af = policy.sql_filter(
                ut_kb::AccessScope::WorkOnly,
                ut_kb::ScopeTable::Artifacts,
                "a",
            );
            if column_exists(&c, "artifacts", "lifecycle")? {
                af.push_and("a.lifecycle='canonical'");
            }
            ut_kb::ScopeFilter {
                sql: format!("e.artifact_id IS NULL OR ({})", af.sql),
                params: af.params,
            }
        } else {
            let mut af = policy.sql_filter(
                ut_kb::AccessScope::WorkOnly,
                ut_kb::ScopeTable::Events,
                "a",
            );
            if column_exists(&c, "artifacts", "lifecycle")? {
                af.push_and("a.lifecycle='canonical'");
            }
            ut_kb::ScopeFilter {
                sql: format!("e.artifact_id IS NULL OR ({})", af.sql),
                params: af.params,
            }
        };
        sql_params.extend(cur_f.params);
        sql_params.extend(ev_f.params);
        format!(
            "SELECT e.id, e.event_key, e.kind, e.ts, e.summary, e.entity_id, lower(e.domain),
                    a.id, a.kind, a.domain, a.title, a.summary, a.uri, a.mtime
             FROM events e
             LEFT JOIN artifacts a ON a.id = e.artifact_id
             WHERE ({}) AND ({})
               AND COALESCE(e.event_key, '') NOT LIKE '{HUB_SYNCED_PREFIX}%'
               AND COALESCE(e.artifact_id, '') NOT LIKE '{HUB_INGESTED_ARTIFACT_PREFIX}%'
               AND lower(e.kind) <> 'sdlc_item'
               AND lower(COALESCE(a.kind, '')) <> 'sdlc_item'
               AND (e.entity_id IN ({ent_marks}) OR lower(e.domain) IN ({dom_marks}){alias_clause})
             ORDER BY e.ts DESC, e.id DESC LIMIT {}",
            cur_f.sql,
            ev_f.sql,
            i64::from(limit.max(1)) * i64::from(SCAN_FACTOR)
        )
    } else {
        sql_params.extend(ev_f.params);
        format!(
            "SELECT e.id, e.event_key, e.kind, e.ts, e.summary, e.entity_id, lower(e.domain),
                    NULL, NULL, NULL, NULL, NULL, NULL, NULL
             FROM events e
             WHERE ({})
               AND COALESCE(e.event_key, '') NOT LIKE '{HUB_SYNCED_PREFIX}%'
               AND lower(e.kind) <> 'sdlc_item'
               AND (e.entity_id IN ({ent_marks}) OR lower(e.domain) IN ({dom_marks}){alias_clause})
             ORDER BY e.ts DESC, e.id DESC LIMIT {}",
            ev_f.sql,
            i64::from(limit.max(1)) * i64::from(SCAN_FACTOR)
        )
    };
    let ent_set: HashSet<String> = entities.iter().cloned().collect();
    let dom_set: HashSet<String> = domains.iter().cloned().collect();
    let mut args: Vec<String> = entities;
    if args.is_empty() {
        args.push(String::new());
    }
    let mut doms = domains;
    if doms.is_empty() {
        doms.push(String::new());
    }
    args.extend(doms);
    args.extend(keys.summary_aliases.iter().cloned());
    sql_params.extend(args.into_iter().map(rusqlite::types::Value::Text));

    let mut stmt = c.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(sql_params), |r| {
        let art = r.get::<_, Option<String>>(7)?.map(|id| ArtifactJoin {
            id,
            kind: r
                .get::<_, Option<String>>(8)
                .ok()
                .flatten()
                .unwrap_or_default(),
            domain: r
                .get::<_, Option<String>>(9)
                .ok()
                .flatten()
                .unwrap_or_default(),
            title: r
                .get::<_, Option<String>>(10)
                .ok()
                .flatten()
                .unwrap_or_default(),
            summary: r
                .get::<_, Option<String>>(11)
                .ok()
                .flatten()
                .unwrap_or_default(),
            uri: r
                .get::<_, Option<String>>(12)
                .ok()
                .flatten()
                .unwrap_or_default(),
            mtime: r.get::<_, Option<i64>>(13).ok().flatten().unwrap_or(0),
        });
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, String>(6)?,
            art,
        ))
    })?;

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for row in rows {
        let (id, key, kind, ts, raw_summary, entity, domain, artifact) = row?;
        let by_key = entity.is_some_and(|e| ent_set.contains(&e)) || dom_set.contains(&domain);
        if !by_key && !keys.summary_mentions(&raw_summary) {
            continue;
        }
        let Some(occurred_at) = parse_ts(&ts) else {
            continue;
        };
        if raw_summary.trim().is_empty()
            && artifact.as_ref().is_none_or(|a| a.title.trim().is_empty())
        {
            continue;
        }
        let key = key
            .filter(|k| !k.trim().is_empty())
            .unwrap_or_else(|| format!("id:{id}"));
        if !seen.insert(key.clone()) {
            continue;
        }

        let (title, summary, quote, source_path, source_url) = if let Some(art) = artifact {
            let title = if art.title.trim().is_empty() {
                raw_summary.trim().to_owned()
            } else {
                art.title.trim().to_owned()
            };
            let chunk_body = if has_chunks {
                read_artifact_excerpt(&c, &art.id)
            } else {
                String::new()
            };
            let candidate_summary = if !art.summary.trim().is_empty() {
                art.summary.as_str()
            } else {
                raw_summary.as_str()
            };
            let summary = if !chunk_body.is_empty()
                && digest::needs_distillation(candidate_summary, &title)
            {
                digest::distill_summary(&title, &chunk_body, candidate_summary, MAX_SUMMARY_CHARS)
            } else if !candidate_summary.trim().is_empty() {
                candidate_summary.trim().to_owned()
            } else {
                title.clone()
            };
            let quote = if !chunk_body.is_empty() {
                digest::distill_excerpt(&title, &chunk_body, MAX_QUOTE_CHARS)
            } else {
                None
            };
            let (source_path, source_url) = resolve_source_links(
                kb_db,
                &art.id,
                &art.domain,
                &art.kind,
                art.mtime,
                &title,
                &art.uri,
            );
            (title, summary, quote, source_path, source_url)
        } else {
            (
                raw_summary.trim().to_owned(),
                raw_summary.trim().to_owned(),
                None,
                None,
                None,
            )
        };

        out.push(KbEvent {
            key,
            kind,
            occurred_at,
            title,
            summary,
            quote,
            source_path,
            source_url,
        });
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.occurred_at));
    out.truncate(limit as usize);
    Ok(out)
}

fn read_status_snapshots(
    kb_db: &Path,
    keys: &ProjectKeys,
    limit: u32,
) -> rusqlite::Result<Vec<ProjectStatusSnapshot>> {
    let c = open_ro(kb_db)?;
    if !table_exists(&c, "artifacts")? {
        return Ok(Vec::new());
    }
    let entities = matching_entities(&c, keys)?;
    let domains = keys.domains();
    if entities.is_empty() && domains.is_empty() && keys.summary_aliases.is_empty() {
        return Ok(Vec::new());
    }
    let ent_marks = vec!["?"; entities.len().max(1)].join(",");
    let dom_marks = vec!["?"; domains.len().max(1)].join(",");
    let alias_clause: String = keys
        .summary_aliases
        .iter()
        .map(|_| " OR instr(lower(title), ?) > 0")
        .collect();
    let policy = ut_kb::ScopePolicy::default();
    let cur_f = if table_exists(&c, "human_overrides")? && column_exists(&c, "artifacts", "mount_id")?
    {
        ut_kb::search::artifact_filter_with_policy(&policy, ut_kb::AccessScope::WorkOnly, "a")
    } else if column_exists(&c, "artifacts", "mount_id")? {
        policy.sql_filter(ut_kb::AccessScope::WorkOnly, ut_kb::ScopeTable::Artifacts, "a")
    } else {
        policy.sql_filter(ut_kb::AccessScope::WorkOnly, ut_kb::ScopeTable::Events, "a")
    };
    let sql = format!(
        "SELECT id, kind, domain, entity_id, title, summary, uri, mtime
         FROM artifacts a
         WHERE ({})
           AND lower(kind) = 'sdlc_item'
           AND (entity_id IN ({ent_marks}) OR lower(domain) IN ({dom_marks}){alias_clause})
         ORDER BY mtime DESC, id DESC LIMIT {}",
        cur_f.sql,
        i64::from(limit.max(1)) * 4
    );
    let ent_set: HashSet<String> = entities.iter().cloned().collect();
    let dom_set: HashSet<String> = domains.iter().cloned().collect();
    let mut args: Vec<String> = entities;
    if args.is_empty() {
        args.push(String::new());
    }
    let mut doms = domains;
    if doms.is_empty() {
        doms.push(String::new());
    }
    args.extend(doms);
    args.extend(keys.summary_aliases.iter().cloned());
    let mut sql_params: Vec<rusqlite::types::Value> = cur_f.params;
    sql_params.extend(args.into_iter().map(rusqlite::types::Value::Text));

    let mut stmt = c.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(sql_params), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?.unwrap_or_default(),
            r.get::<_, Option<String>>(6)?.unwrap_or_default(),
            r.get::<_, i64>(7)?,
        ))
    })?;

    let mut out = Vec::new();
    let mut seen_labels = HashSet::new();
    for row in rows {
        let (id, kind, domain, entity, title, raw_summary, uri, mtime) = row?;
        let by_key = entity.is_some_and(|e| ent_set.contains(&e))
            || dom_set.contains(&domain.to_lowercase());
        if !by_key && !keys.summary_mentions(&title) {
            continue;
        }
        let label = calm_snapshot_label(&title);
        if !seen_labels.insert(label.to_lowercase()) {
            continue;
        }
        let summary = calm_snapshot_summary(&raw_summary, &title);
        let (source_path, source_url) =
            resolve_source_links(kb_db, &id, &domain, &kind, mtime, &title, &uri);
        out.push(ProjectStatusSnapshot {
            id,
            label,
            summary,
            source: kind,
            updated_at: mtime.saturating_mul(1000),
            source_path,
            source_url,
        });
        if out.len() >= limit as usize {
            break;
        }
    }
    Ok(out)
}

/// Strips bracketed prefixes like `[8580]` and score suffixes like `· B (76.2)` or `：C (58.0)`
/// from snapshot labels.
fn calm_snapshot_label(title: &str) -> String {
    let mut s = title.trim();
    if let Some(rest) = s.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        s = rest[end + 1..].trim();
    }
    let head = s.split(['·', '：']).next().unwrap_or(s).trim();
    if head.is_empty() {
        title.trim().to_owned()
    } else {
        head.to_owned()
    }
}

/// Reorders SDLC snapshot segments so operational facts (site stage, Jira, commits, branches) come
/// first and letter grades sit quietly at the end.
fn calm_snapshot_summary(raw_summary: &str, fallback_title: &str) -> String {
    let src = if raw_summary.trim().is_empty() {
        fallback_title.trim()
    } else {
        raw_summary.trim()
    };
    let mut facts = Vec::new();
    let mut score_tail = Vec::new();
    for seg in src.split('·').map(str::trim).filter(|s| !s.is_empty()) {
        let lower = seg.to_ascii_lowercase();
        if lower.starts_with("sdlc ") || seg.starts_with("健康度") || seg.starts_with("评分") {
            score_tail.push(seg.to_owned());
        } else {
            facts.push(seg.to_owned());
        }
    }
    facts.extend(score_tail);
    if facts.is_empty() {
        src.to_owned()
    } else {
        facts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_in_every_shape_the_kb_holds() {
        assert_eq!(parse_ts("1765000000000"), Some(1_765_000_000_000));
        assert_eq!(parse_ts("1765000000"), Some(1_765_000_000_000));
        assert_eq!(parse_ts("2025-12-06T05:46:40Z"), Some(1_765_000_000_000));
        assert_eq!(
            parse_ts("2025-12-06T13:46:40+08:00"),
            Some(1_765_000_000_000)
        );
        assert_eq!(parse_ts("2025-12-06 05:46:40"), Some(1_765_000_000_000));
        assert!(parse_ts("2025-12-06").is_some());
        assert_eq!(parse_ts("not a date"), None);
        assert_eq!(parse_ts(""), None);
    }

    #[test]
    fn short_keys_are_ignored_and_entities_match_by_id_tail_name_or_alias() {
        let k = ProjectKeys::new(["pj_1", "Harbor Roster", "x", "harbor-roster"]);
        assert_eq!(k.names, vec!["pj_1", "harbor roster", "harbor-roster"]);
        assert!(k.matches_entity("project:harbor-roster", "whatever", "[]"));
        assert!(k.matches_entity("e1", "Harbor Roster", "[]"));
        assert!(k.matches_entity("e2", "HR", "[\"harbor-roster\"]"));
        assert!(!k.matches_entity("e3", "Other", "[\"x\"]"));
    }

    #[test]
    fn aliases_join_entity_keys_and_only_distinctive_ones_scan_summaries() {
        let k = ProjectKeys::with_aliases(
            ["pj_1", "Harbor Roster"],
            ["PRJ-9001", "HR", "port", "码头甲", "甲二"],
        );
        assert!(k.matches_entity("e9", "Whatever", "[\"prj-9001\"]"));
        assert!(k.matches_entity("e8", "HR", "[]"));
        assert_eq!(k.summary_aliases, vec!["prj-9001", "port", "码头甲"]);
        assert!(k.summary_mentions("Signed off PRJ-9001 deliverables"));
        assert!(!k.summary_mentions("weekly report"));
        assert!(!k.summary_mentions("HR sync"));
    }

    fn kb_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let d = tempfile::TempDir::new().unwrap();
        let p = d.path().join("ut-kb.sqlite");
        let c = Connection::open(&p).unwrap();
        c.execute_batch(
            "CREATE TABLE entities(id TEXT, kind TEXT, domain TEXT, name TEXT, aliases_json TEXT);
             CREATE TABLE events(id INTEGER PRIMARY KEY, event_key TEXT, kind TEXT, ts TEXT, summary TEXT,
                                 entity_id TEXT, domain TEXT, sensitivity TEXT);
             INSERT INTO entities VALUES ('ent:dock','project','work:ops','Dock Board','[\"Dock-Alpha\"]');
             INSERT INTO entities VALUES ('ent:generic','org','work:ops','Ops Office','[]');
             INSERT INTO events VALUES (1,'k1','note','2026-01-01','Dock board kickoff','ent:dock','work:ops','public_work');
             INSERT INTO events VALUES (2,'k2','note','2026-01-02','PRJ-9001 acceptance passed','ent:generic','work:ops','public_work');
             INSERT INTO events VALUES (3,'k3','note','2026-01-03','prj-9001 handover call',NULL,'work:misc','internal');
             INSERT INTO events VALUES (4,'k4','note','2026-01-04','PRJ-9001 private diary',NULL,'work:misc','private_self');
             INSERT INTO events VALUES (5,'k5','note','2026-01-05','PRJ-9001 study notes',NULL,'study:notes','public_work');
             INSERT INTO events VALUES (6,'k6','note','2026-01-06','PRJ-90011 is someone else',NULL,'work:misc','internal');
             INSERT INTO events VALUES (7,'hub:project_events:1','note','2026-01-07','PRJ-9001 synced',NULL,'work:misc','internal');
             INSERT INTO events VALUES (8,'k8','note','2026-01-08','weekly report',NULL,'work:misc','internal');",
        )
        .unwrap();
        (d, p)
    }

    #[test]
    fn project_events_follow_aliases_into_entities_and_summaries_work_only() {
        let (_d, p) = kb_fixture();
        // Without aliases nothing here is the project's.
        let plain = ProjectKeys::new(["pj_1", "Harbor Roster"]);
        assert!(project_events(&p, &plain, 20).is_empty());

        let k = ProjectKeys::with_aliases(
            ["pj_1", "Harbor Roster"],
            ["Dock-Alpha", "PRJ-9001", "port"],
        );
        let keys: Vec<String> = project_events(&p, &k, 20)
            .into_iter()
            .map(|e| e.key)
            .collect();
        // k1 via the aliased entity, k2 (generic entity) and k3 (no entity) via the summary; never the
        // private_self row, the study row, a longer code, the hub's own copy, or `port` inside `report`.
        assert_eq!(keys, vec!["k3", "k2", "k1"]);
    }

    #[test]
    fn sdlc_items_leave_timeline_and_surface_as_calm_status_snapshots() {
        let d = tempfile::TempDir::new().unwrap();
        let p = d.path().join("ut-kb.sqlite");
        let c = Connection::open(&p).unwrap();
        c.execute_batch(
            "CREATE TABLE entities(id TEXT, kind TEXT, domain TEXT, name TEXT, aliases_json TEXT);
             CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, entity_id TEXT,
                                    title TEXT, summary TEXT, uri TEXT, mtime INTEGER, sensitivity TEXT);
             CREATE TABLE chunks(id INTEGER PRIMARY KEY, artifact_id TEXT, ordinal INTEGER, raw_text TEXT);
             CREATE TABLE events(id INTEGER PRIMARY KEY, event_key TEXT, kind TEXT, ts TEXT, summary TEXT,
                                 entity_id TEXT, domain TEXT, artifact_id TEXT, sensitivity TEXT);
             INSERT INTO entities VALUES ('ent:proj:harbor','project','work:project:harbor','Harbor','[]');
             INSERT INTO artifacts VALUES (
               'plugin:board:harbor','sdlc_item','work:project:harbor','ent:proj:harbor',
               '[board] Harbor Roster · B (74.5)',
               'SDLC B (74.5) · 提交 38 · Jira 稳定 (6未关) · 现场 联调 (2026-12-10)',
               'https://board.example.test/harbor',1765353600,'standard'
             );
             INSERT INTO artifacts VALUES (
               'feishu:mail:m-1','feishu_mail','work:project:harbor','ent:proj:harbor',
               '泊位排班确认','各位同事好：以下为最新排班，详情见下',
               'source://feishu:mail:m-1',1765357200,'standard'
             );
             INSERT INTO chunks VALUES (
               1,'feishu:mail:m-1',0,
               'From: Alice <alice@localhost>\n\n各位同事好：\n本周三完成 2 号泊位压力测试，吞吐达标。'
             );
             INSERT INTO events VALUES (
               1,'src:plugin:board:harbor','sdlc_item','2026-12-10T08:00:00Z',
               '[board] Harbor Roster','ent:proj:harbor','work:project:harbor','plugin:board:harbor','standard'
             );
             INSERT INTO events VALUES (
               2,'src:feishu:mail:m-1','feishu_mail','2026-12-10T09:00:00Z',
               '泊位排班确认','ent:proj:harbor','work:project:harbor','feishu:mail:m-1','standard'
             );
             INSERT INTO events VALUES (
               3,'hub_copy','note','2026-12-10T10:00:00Z',
               'duplicated hub event','ent:proj:harbor','work:project:harbor','ingest:hub:project_events:pe_1','standard'
             );",
        )
        .unwrap();

        let keys = ProjectKeys::new(["pj_harbor", "harbor", "Harbor"]);
        let timeline = project_events(&p, &keys, 20);
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline[0].key, "src:feishu:mail:m-1");
        assert_eq!(timeline[0].title, "泊位排班确认");
        assert!(
            timeline[0].summary.contains("2 号泊位压力测试"),
            "{}",
            timeline[0].summary
        );
        assert!(
            !timeline[0].summary.contains("各位同事好"),
            "{}",
            timeline[0].summary
        );
        assert!(
            timeline[0]
                .quote
                .as_deref()
                .is_some_and(|q| q.contains("2 号泊位压力测试"))
        );

        let snaps = project_status_snapshots(&p, &keys, 8);
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].label, "Harbor Roster");
        assert!(
            snaps[0].summary.starts_with("提交 38 · Jira 稳定"),
            "{}",
            snaps[0].summary
        );
        assert!(snaps[0].summary.ends_with("SDLC B (74.5)"));
        assert_eq!(
            snaps[0].source_url.as_deref(),
            Some("https://board.example.test/harbor")
        );
    }
}
