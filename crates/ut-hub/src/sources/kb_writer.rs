//! The one place external source items are written: `ut-kb.sqlite` (artifact + chunks + FTS + event)
//! and, for work items tied to one project, that project's timeline in `ut.db`.
//!
//! Rules every collector gets for free:
//! - Idempotent: artifacts by `id`, KB events by `event_key = src:<id>`, project events by a hash of `id`.
//!   An unchanged item writes nothing.
//! - Domain isolation: a `personal` item is always `personal:*` + `private_self`, never attributed to a
//!   project, never on a timeline, so `WorkOnly` scopes cannot see it.
//! - Anti-laundering: nothing here touches KB `claims`. A mail or a PR is evidence of what someone said,
//!   not a fact the KB asserts.

use std::collections::BTreeSet;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use ut_kb::model::Sensitivity;
use ut_kb::store::{
    Store as KbStore, StoreError as KbStoreError, index_chunk_fts, unindex_chunk_fts,
};
use ut_protocol::api::views::EntityKind;

use super::SourceError;
use super::config::SourceDomain;
use super::digest::{self, ArchiveDocument};
use super::hubdb::HubDb;
use crate::config::project::{mentions_alias, project_aliases};
use crate::store::{ChangeOp, entity_str};

/// Body text kept per item in KB chunks/FTS; lossless copies are archived on disk.
pub const MAX_BODY_BYTES: usize = 32 * 1024;
const MAX_TITLE_CHARS: usize = 200;
const MAX_SUMMARY_CHARS: usize = 280;
const MAX_QUOTE_CHARS: usize = 1600;
const PROJECT_EVENT_CATEGORIES: [&str; 6] = [
    "decision",
    "blocker",
    "progress",
    "milestone",
    "note",
    "other",
];

/// One normalized item from any collector.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceItem {
    /// Stable, namespaced id (`feishu:mail:<id>`, `github:pr:<repo>#<n>`, `plugin:<p>:<id>`): the KB
    /// artifact id and the `src:<id>` event key.
    pub id: String,
    /// `feishu_mail`, `git_pr`, `git_issue`, `git_activity`, `git_commit`, `external_item`, …
    pub kind: String,
    pub title: String,
    pub summary: String,
    /// Empty = event only (no artifact, no chunks).
    pub body: String,
    pub url: Option<String>,
    /// Unix ms; `None` = now.
    pub ts_ms: Option<i64>,
    pub domain: SourceDomain,
    /// A project id, slug, name or alias, or free text mentioning one.
    pub project_hint: Option<String>,
    /// `decision | blocker | progress | milestone | note | other`; anything else is dropped.
    pub category: Option<String>,
    /// Also put it on the matched project's timeline (`ut.db` `project_events`).
    pub emit_project_event: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WriteReport {
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
    /// Items attributed to a project.
    pub attributed: u64,
    pub project_events: u64,
}

impl WriteReport {
    pub fn add(&mut self, o: &Self) {
        self.added += o.added;
        self.updated += o.updated;
        self.unchanged += o.unchanged;
        self.attributed += o.attributed;
        self.project_events += o.project_events;
    }
}

/// An active project as attribution sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRef {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub root_path: String,
    pub config_json: Option<String>,
}

/// Long enough to mean something in free text (same idea as the KB timeline's distinctive aliases).
fn distinctive(key: &str) -> bool {
    let n = key.trim().chars().count();
    if key.is_ascii() { n >= 4 } else { n >= 2 }
}

impl ProjectRef {
    fn exact_keys(&self) -> impl Iterator<Item = &str> {
        [self.id.as_str(), self.slug.as_str(), self.name.as_str()]
            .into_iter()
            .chain(self.aliases.iter().map(String::as_str))
    }
    fn text_keys(&self) -> impl Iterator<Item = &str> {
        [self.slug.as_str(), self.name.as_str()]
            .into_iter()
            .chain(self.aliases.iter().map(String::as_str))
            .filter(|k| distinctive(k))
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProjectIndex {
    pub projects: Vec<ProjectRef>,
}

impl ProjectIndex {
    /// Active projects from `ut.db`; an older database without `projects` is an empty index.
    pub fn load(c: &Connection) -> rusqlite::Result<Self> {
        let exists: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='projects')",
            [],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(Self::default());
        }
        let mut st = c.prepare(
            "SELECT id, slug, name, root_path, config_json FROM projects
             WHERE archived_at IS NULL ORDER BY slug",
        )?;
        let projects = st
            .query_map([], |r| {
                let config_json: Option<String> = r.get(4)?;
                Ok(ProjectRef {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    name: r.get(2)?,
                    aliases: config_json
                        .as_deref()
                        .map(project_aliases)
                        .unwrap_or_default(),
                    root_path: r.get(3)?,
                    config_json,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Self { projects })
    }

    /// The one project `hint` names exactly (id, slug, name, alias), else the one project whose slug, name
    /// or distinctive alias `hint`/`text` mention at word edges. Two candidates = no answer.
    pub fn resolve(&self, hint: Option<&str>, text: &str) -> Option<&ProjectRef> {
        let hint = hint.map(str::trim).filter(|h| !h.is_empty());
        if let Some(h) = hint {
            let exact: Vec<&ProjectRef> = self
                .projects
                .iter()
                .filter(|p| p.exact_keys().any(|k| k.trim().eq_ignore_ascii_case(h)))
                .collect();
            match exact.as_slice() {
                [one] => return Some(one),
                [] => {}
                _ => return None,
            }
        }
        let hay = format!("{}\n{text}", hint.unwrap_or(""));
        let hits: Vec<&ProjectRef> = self
            .projects
            .iter()
            .filter(|p| p.text_keys().any(|k| mentions_alias(&hay, k)))
            .collect();
        match hits.as_slice() {
            [one] => Some(one),
            _ => None,
        }
    }
}

/// Where an item goes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Placement {
    domain: String,
    sensitivity: Sensitivity,
    project: Option<ProjectRef>,
}

fn personal_domain(kind: &str) -> &'static str {
    if kind.contains("mail") {
        "personal:mail"
    } else {
        "personal:source"
    }
}

fn place(item: &SourceItem, projects: &ProjectIndex) -> Placement {
    match item.domain {
        // Never attributed, never `work:*`, whatever the hint says.
        SourceDomain::Personal => Placement {
            domain: personal_domain(&item.kind).to_owned(),
            sensitivity: Sensitivity::PrivateSelf,
            project: None,
        },
        SourceDomain::Work => {
            let text = format!("{}\n{}", item.title, item.summary);
            let project = projects
                .resolve(item.project_hint.as_deref(), &text)
                .cloned();
            let domain = project.as_ref().map_or_else(
                || "work:main".to_owned(),
                |p| format!("work:project:{}", p.slug),
            );
            Placement {
                domain,
                sensitivity: Sensitivity::Standard,
                project,
            }
        }
    }
}

fn clip(s: &str, max_chars: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn clip_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n\n…(truncated)", &s[..end])
}

fn category(item: &SourceItem) -> Option<String> {
    item.category
        .as_deref()
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| PROJECT_EVENT_CATEGORIES.contains(&c.as_str()))
}

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map_or_else(|_| ms.to_string(), |t| t.to_string())
}

fn sha_hex(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0x1f]);
    }
    hex::encode(h.finalize())
}

/// Deterministic `project_events.id` for a source item.
pub fn project_event_id(item_id: &str) -> String {
    format!("pe_src_{}", &sha_hex(&[item_id])[..16])
}

fn mount_id(kind: &str) -> String {
    format!("source:{kind}")
}

/// Opens (creating if needed) `kb_db`, resolves projects from `hub` and writes `items`. One KB transaction
/// for the batch, then one `ut.db` transaction for the project events it produced.
pub fn upsert_source_records(
    kb_db: &Path,
    hub: Option<&HubDb>,
    items: &[SourceItem],
) -> Result<WriteReport, SourceError> {
    if items.is_empty() {
        return Ok(WriteReport::default());
    }
    let projects = match hub {
        Some(h) if items.iter().any(|i| i.domain == SourceDomain::Work) => {
            h.read(ProjectIndex::load)?
        }
        _ => ProjectIndex::default(),
    };
    let kb = open_or_create_kb(kb_db)?;
    let (mut report, timeline, removed) = upsert_into_kb(kb_db, &kb, &projects, items)?;
    if let Some(h) = hub
        && (!timeline.is_empty() || !removed.is_empty())
    {
        report.project_events = h.write(move |c, now| {
            let added = write_project_events(c, now, &timeline)?;
            let deleted = delete_project_events(c, now, &removed)?;
            Ok(added + deleted)
        })?;
    }
    Ok(report)
}

/// Single-item form of [`upsert_source_records`].
pub fn upsert_source_record(
    kb_db: &Path,
    hub: Option<&HubDb>,
    item: &SourceItem,
) -> Result<WriteReport, SourceError> {
    upsert_source_records(kb_db, hub, std::slice::from_ref(item))
}

pub(crate) fn open_or_create_kb(kb_db: &Path) -> Result<KbStore, SourceError> {
    match KbStore::open(kb_db) {
        Ok(s) => Ok(s),
        Err(KbStoreError::Missing(_)) => Ok(KbStore::create(kb_db)?),
        Err(e) => Err(e.into()),
    }
}

/// A project event to write after the KB commit.
#[derive(Debug, Clone)]
struct TimelineRow {
    id: String,
    project_id: String,
    category: String,
    title: String,
    summary: String,
    source: String,
    quote: Option<String>,
    source_path: Option<String>,
    source_url: Option<String>,
    occurred_at: i64,
}

fn upsert_into_kb(
    kb_db: &Path,
    kb: &KbStore,
    projects: &ProjectIndex,
    items: &[SourceItem],
) -> Result<(WriteReport, Vec<TimelineRow>, BTreeSet<String>), SourceError> {
    let now_ms = crate::store::now_ms();
    let mut timeline = Vec::new();
    let mut removed = BTreeSet::new();
    let report = kb.transaction(|tx| {
        let mut report = WriteReport::default();
        let mut mounts = BTreeSet::new();
        for item in items {
            if item.id.trim().is_empty() || item.title.trim().is_empty() {
                continue;
            }
            let p = place(item, projects);
            let entity = match &p.project {
                Some(proj) => Some(upsert_entity(tx, proj, now_ms)?),
                None => None,
            };
            if p.project.is_some() {
                report.attributed += 1;
            }
            let ts = item.ts_ms.unwrap_or(now_ms);
            let mtime_secs = ts.div_euclid(1000);
            let title = clip(&item.title, MAX_TITLE_CHARS);
            let raw_body = item.body.trim();
            let summary = if !raw_body.is_empty()
                && digest::needs_distillation(&item.summary, &title)
            {
                digest::distill_summary(&title, raw_body, &item.summary, MAX_SUMMARY_CHARS)
            } else if item.summary.trim().is_empty() {
                title.clone()
            } else {
                clip(&item.summary, MAX_SUMMARY_CHARS)
            };
            let quote = if raw_body.is_empty() {
                None
            } else {
                digest::distill_excerpt(&title, raw_body, MAX_QUOTE_CHARS)
            };
            let body = clip_bytes(raw_body, MAX_BODY_BYTES);
            let source_path = if raw_body.is_empty() {
                None
            } else {
                match digest::write_source_archive(&ArchiveDocument {
                    kb_db,
                    domain: &p.domain,
                    kind: &item.kind,
                    mtime_secs,
                    item_id: &item.id,
                    title: &title,
                    url: item.url.as_deref(),
                    raw_body,
                }) {
                    Ok(path) => Some(path.to_string_lossy().into_owned()),
                    Err(err) => {
                        tracing::warn!(
                            item_id = %item.id,
                            error = %err,
                            "writing lossless source archive failed"
                        );
                        None
                    }
                }
            };
            let cat = category(item);
            let event_kind = cat.clone().unwrap_or_else(|| item.kind.clone());
            // A source without a time must not look changed on every run just because `now` moved.
            let ts_s = item.ts_ms.map(|t| t.to_string()).unwrap_or_default();
            let hash = sha_hex(&[
                &p.domain,
                p.sensitivity.as_str(),
                entity.as_deref().unwrap_or(""),
                &item.kind,
                &title,
                &summary,
                &body,
                item.url.as_deref().unwrap_or(""),
                &ts_s,
                &event_kind,
            ]);
            let mount = mount_id(&item.kind);
            let artifact_id = (!body.is_empty()).then(|| item.id.clone());
            let state = match &artifact_id {
                Some(id) => upsert_artifact(
                    tx,
                    &ArtifactRow {
                        id,
                        kind: &item.kind,
                        domain: &p.domain,
                        entity: entity.as_deref(),
                        mount: &mount,
                        uri: item
                            .url
                            .clone()
                            .unwrap_or_else(|| format!("source://{}", item.id)),
                        title: &title,
                        summary: &summary,
                        body: &body,
                        mtime: mtime_secs,
                        hash: &hash,
                        sensitivity: p.sensitivity,
                    },
                )?,
                None => event_state(tx, &item.id, &hash)?,
            };
            if let Some(id)=&artifact_id {
                ut_kb::curation::apply_record_override(tx,id)?;
            } else {
                // A source can retract its body while retaining an event.
                tx.execute("UPDATE artifacts SET lifecycle='legacy', lifecycle_source='ingest_missing',superseded_by=NULL,content_sha256='' WHERE id=? AND category='external_source'",[&item.id])?;
            }
            mounts.insert(mount.clone());
            let event_summary = if summary.eq_ignore_ascii_case(&title) {
                title.clone()
            } else {
                clip(
                    &format!("{title} — {summary}"),
                    MAX_TITLE_CHARS + MAX_SUMMARY_CHARS,
                )
            };
            match state {
                RowState::Unchanged => {
                    report.unchanged += 1;
                }
                RowState::Added | RowState::Updated => {
                    if state == RowState::Added {
                        report.added += 1;
                    } else {
                        report.updated += 1;
                    }
                    tx.execute(
                        "INSERT INTO events(event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity,source_version)
                         VALUES(?,?,?,?,?,?,?,?,?,?)
                         ON CONFLICT(event_key) DO UPDATE SET kind=excluded.kind, domain=excluded.domain,
                           entity_id=excluded.entity_id, ts=excluded.ts, agent=excluded.agent,
                           summary=excluded.summary, artifact_id=excluded.artifact_id,
                           sensitivity=excluded.sensitivity,source_version=excluded.source_version",
                        params![
                            format!("src:{}", item.id),
                            event_kind,
                            p.domain,
                            entity,
                            iso(ts),
                            format!("{mount}#{hash}"),
                            event_summary,
                            artifact_id,
                            p.sensitivity.as_str(),artifact_id.as_ref().map(|_| &hash)
                        ],
                    )?;

                }
            }
            // Re-checked here although `place` never attributes personal items: the timeline is work-only.
            if item.domain == SourceDomain::Work
                && item.emit_project_event
                && !item.kind.eq_ignore_ascii_case("sdlc_item")
                && let Some(proj) = &p.project
                && tx.query_row(&format!("SELECT EXISTS(SELECT 1 FROM events e WHERE e.event_key=? AND {})",ut_kb::search::event_filter(ut_kb::AccessScope::WorkOnly,"e",false)),[format!("src:{}",item.id)],|row|row.get::<_,bool>(0))?
            {
                let id = project_event_id(&item.id);
                removed.remove(&id);
                timeline.push(TimelineRow {
                    id,
                    project_id: proj.id.clone(),
                    category: cat.clone().unwrap_or_else(|| "external".into()),
                    title: title.clone(),
                    summary: summary.clone(),
                    source: item.kind.clone(),
                    quote,
                    source_path,
                    source_url: item.url.clone(),
                    occurred_at: ts,
                });
            } else {
                removed.insert(project_event_id(&item.id));
            }
        }
        let now = now_ms.div_euclid(1000).to_string();
        for m in mounts {
            tx.execute(
                "INSERT INTO freshness(id,last_source_seen_at,last_ingested_at,last_successful_sync_at,last_indexed_at,stale_reason,migration_epoch)
                 VALUES(?1,?2,?2,?2,?2,NULL,'rust-v030')
                 ON CONFLICT(id) DO UPDATE SET last_source_seen_at=excluded.last_source_seen_at,
                   last_ingested_at=excluded.last_ingested_at, last_successful_sync_at=excluded.last_successful_sync_at,
                   last_indexed_at=excluded.last_indexed_at, stale_reason=NULL",
                params![m, now],
            )?;
        }
        Ok(report)
    })?;
    Ok((report, timeline, removed))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowState {
    Added,
    Updated,
    Unchanged,
}

struct ArtifactRow<'a> {
    id: &'a str,
    kind: &'a str,
    domain: &'a str,
    entity: Option<&'a str>,
    mount: &'a str,
    uri: String,
    title: &'a str,
    summary: &'a str,
    body: &'a str,
    mtime: i64,
    hash: &'a str,
    sensitivity: Sensitivity,
}

fn upsert_artifact(c: &Connection, a: &ArtifactRow<'_>) -> Result<RowState, KbStoreError> {
    let old: Option<String> = c
        .query_row(
            "SELECT content_sha256 FROM artifacts WHERE id=?",
            [a.id],
            |r| r.get(0),
        )
        .optional()?;
    if old.as_deref() == Some(a.hash) {
        return Ok(RowState::Unchanged);
    }
    c.execute(
        "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,source_size,
                               content_sha256,sensitivity,doc_class,classification_source,lifecycle,lifecycle_source)
         VALUES(?,?,'external_source',?,?,?,?,?,?,?,?,?,?,'external','source_sync','canonical','source_sync')
         ON CONFLICT(id) DO UPDATE SET kind=excluded.kind, domain=excluded.domain, entity_id=excluded.entity_id,
           mount_id=excluded.mount_id, uri=excluded.uri, title=excluded.title, summary=excluded.summary,
           mtime=excluded.mtime, source_size=excluded.source_size, content_sha256=excluded.content_sha256,
           sensitivity=excluded.sensitivity, lifecycle='canonical', lifecycle_source='source_sync',
           superseded_by=NULL",
        params![
            a.id,
            a.kind,
            a.domain,
            a.entity,
            a.mount,
            a.uri,
            a.title,
            a.summary,
            a.mtime,
            a.body.len() as i64,
            a.hash,
            a.sensitivity.as_str()
        ],
    )?;
    // Old chunks leave the index with the tokens they were indexed with, then new ones go in.
    let old_chunks: Vec<(i64, String, String)> = c
        .prepare("SELECT id, heading, raw_text FROM chunks WHERE artifact_id=?")?
        .query_map([a.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, heading, text) in &old_chunks {
        unindex_chunk_fts(c, *id, heading, text)?;
    }
    c.execute("DELETE FROM chunks WHERE artifact_id=?", [a.id])?;
    for (ordinal, (heading, text)) in ut_kb::ingest::split_document(a.body)
        .into_iter()
        .enumerate()
    {
        let heading = if heading.is_empty() {
            a.title.to_owned()
        } else {
            heading
        };
        c.execute(
            "INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES(?,?,?,?,?,?,?)",
            params![
                a.id,
                a.domain,
                a.entity,
                ordinal as i64,
                heading,
                text,
                ut_kb::search::estimate_tokens(&text)
            ],
        )?;
        index_chunk_fts(c, c.last_insert_rowid(), &heading, &text)?;
    }
    Ok(if old.is_some() {
        RowState::Updated
    } else {
        RowState::Added
    })
}

/// For event-only items the content hash rides in `agent` (`<mount>#<hash>`).
fn event_state(c: &Connection, id: &str, hash: &str) -> Result<RowState, KbStoreError> {
    let agent: Option<String> = c
        .query_row(
            "SELECT agent FROM events WHERE event_key=?",
            [format!("src:{id}")],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match agent {
        None => RowState::Added,
        Some(a) if a.ends_with(&format!("#{hash}")) => RowState::Unchanged,
        Some(_) => RowState::Updated,
    })
}

/// `ent:proj:<slug>` (the KB timeline matches an entity by its id's last segment = the slug).
fn upsert_entity(c: &Connection, p: &ProjectRef, now_ms: i64) -> Result<String, KbStoreError> {
    let id = format!("ent:proj:{}", p.slug);
    let aliases = serde_json::to_string(&p.aliases).unwrap_or_else(|_| "[]".into());
    c.execute(
        "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at)
         VALUES(?1,'project',?2,?3,'',?4,?5)
         ON CONFLICT(id) DO UPDATE SET name=excluded.name, aliases_json=excluded.aliases_json,
           updated_at=excluded.updated_at
         WHERE entities.name IS NOT excluded.name OR entities.aliases_json IS NOT excluded.aliases_json",
        params![
            id,
            format!("work:project:{}", p.slug),
            p.name,
            aliases,
            iso(now_ms)
        ],
    )?;
    Ok(id)
}

/// Upserts `rows` into `project_events` and emits one `project` change per touched project. Returns how
/// many rows were inserted or changed.
fn write_project_events(c: &Connection, now: i64, rows: &[TimelineRow]) -> rusqlite::Result<u64> {
    let exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='project_events')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(0);
    }
    let mut touched = BTreeSet::new();
    let mut n = 0;
    for r in rows {
        // Only live projects (one may have been archived since attribution read the list).
        let live: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1 AND archived_at IS NULL)",
            [&r.project_id],
            |x| x.get(0),
        )?;
        if !live {
            continue;
        }
        let changed = c.execute(
            "INSERT INTO project_events(
                id, project_id, category, title, summary, source, quote, source_path, source_url, occurred_at, created_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET project_id = excluded.project_id, category = excluded.category,
               title = excluded.title, summary = excluded.summary, quote = excluded.quote,
               source_path = excluded.source_path, source_url = excluded.source_url,
               occurred_at = excluded.occurred_at
             WHERE project_events.project_id IS NOT excluded.project_id
                OR project_events.category IS NOT excluded.category
                OR project_events.title IS NOT excluded.title
                OR project_events.summary IS NOT excluded.summary
                OR project_events.quote IS NOT excluded.quote
                OR project_events.source_path IS NOT excluded.source_path
                OR project_events.source_url IS NOT excluded.source_url
                OR project_events.occurred_at IS NOT excluded.occurred_at",
            params![
                r.id,
                r.project_id,
                r.category,
                r.title,
                r.summary,
                r.source,
                r.quote,
                r.source_path,
                r.source_url,
                r.occurred_at,
                now
            ],
        )?;
        if changed > 0 {
            n += 1;
            touched.insert(r.project_id.clone());
        }
    }
    // Same row `WriteTx::emit` writes, so subscribed desktop dossiers refresh at once.
    for p in touched {
        c.execute(
            "INSERT INTO change_log(ts, entity, ref, op) VALUES (?1, ?2, ?3, ?4)",
            params![
                now,
                entity_str(EntityKind::Project),
                p,
                ChangeOp::Upsert.as_str()
            ],
        )?;
    }
    Ok(n)
}

/// Revoke only the projection for the observed source when it stops qualifying for work.
fn delete_project_events(
    c: &Connection,
    now: i64,
    ids: &BTreeSet<String>,
) -> rusqlite::Result<u64> {
    let exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='project_events')",
        [],
        |r| r.get(0),
    )?;
    if ids.is_empty() || !exists {
        return Ok(0);
    }
    let mut delete = c.prepare("DELETE FROM project_events WHERE id=? RETURNING project_id")?;
    let mut touched = BTreeSet::new();
    let mut deleted = 0;
    for id in ids {
        if let Some(project) = delete
            .query_row([id], |r| r.get::<_, Option<String>>(0))
            .optional()?
        {
            deleted += 1;
            touched.insert(project);
        }
    }
    for project in touched {
        c.execute(
            "INSERT INTO change_log(ts,entity,ref,op) VALUES (?,?,?,?)",
            params![
                now,
                entity_str(EntityKind::Project),
                project,
                ChangeOp::Upsert.as_str()
            ],
        )?;
    }
    Ok(deleted)
}

/// Which of `ids` already exist as KB artifacts (read-only; a missing KB has none).
pub fn existing_artifact_ids(kb_db: &Path, ids: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if ids.is_empty() || !kb_db.is_file() {
        return out;
    }
    let Ok(pool) = ut_kb::store::ReadPool::open(kb_db) else {
        return out;
    };
    let Ok(conn) = pool.connection() else {
        return out;
    };
    let Ok(mut st) = conn.prepare("SELECT 1 FROM artifacts WHERE id = ?1") else {
        return out;
    };
    for id in ids {
        if st.exists([id]).unwrap_or(false) {
            out.insert(id.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::testutil::{hub_with_projects, kb_count};
    use ut_kb::model::AccessScope;
    use ut_kb::search;

    fn work(id: &str, title: &str) -> SourceItem {
        SourceItem {
            id: id.into(),
            kind: "external_item".into(),
            title: title.into(),
            summary: String::new(),
            body: format!("# {title}\n\nharbor roster details"),
            emit_project_event: true,
            ..Default::default()
        }
    }

    #[test]
    fn resolve_is_unique_and_word_edged() {
        let idx = ProjectIndex {
            projects: vec![
                ProjectRef {
                    id: "pj_a".into(),
                    slug: "harbor-roster".into(),
                    name: "Harbor Roster".into(),
                    aliases: vec!["PRJ-9001".into()],
                    root_path: String::new(),
                    config_json: None,
                },
                ProjectRef {
                    id: "pj_b".into(),
                    slug: "dock-board".into(),
                    name: "Dock Board".into(),
                    aliases: vec![],
                    root_path: String::new(),
                    config_json: None,
                },
            ],
        };
        assert_eq!(idx.resolve(Some("pj_b"), "").unwrap().id, "pj_b");
        assert_eq!(idx.resolve(Some("prj-9001"), "").unwrap().id, "pj_a");
        assert_eq!(
            idx.resolve(None, "Re: PRJ-9001 handover").unwrap().id,
            "pj_a"
        );
        assert!(idx.resolve(None, "PRJ-90011 is someone else").is_none());
        assert!(idx.resolve(None, "Harbor Roster vs Dock Board").is_none());
        assert!(idx.resolve(None, "weekly report").is_none());
    }

    #[tokio::test]
    async fn work_items_attribute_search_and_timeline_without_claims() {
        let (dir, hub) = hub_with_projects().await;
        let kb_db = dir.path().join("ut-kb.sqlite");
        let item = SourceItem {
            ts_ms: Some(1_765_000_000_000),
            ..work("plugin:t:1", "PRJ-9001 acceptance passed")
        };
        let h = hub.clone();
        let kb = kb_db.clone();
        let it = item.clone();
        let r = tokio::task::spawn_blocking(move || upsert_source_record(&kb, Some(&h), &it))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((r.added, r.attributed, r.project_events), (1, 1, 1));

        // Searchable in work scope, attributed to the project's domain and entity.
        let pool = ut_kb::store::ReadPool::open(&kb_db).unwrap();
        let hits =
            search::search(&pool, AccessScope::WorkOnly, "roster details", None, 10, 0).unwrap();
        assert_eq!(hits.hits[0].domain, "work:project:harbor-roster");
        let c = pool.connection().unwrap();
        let ent: String = c
            .query_row(
                "SELECT entity_id FROM artifacts WHERE id='plugin:t:1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ent, "ent:proj:harbor-roster");
        assert_eq!(kb_count(&kb_db, "claims"), 0);

        // On the timeline, with filtered summary, quote, archive source path and a project change.
        let (title, summary, src, quote, source_path): (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
        ) = hub
            .read(|c| {
                c.query_row(
                    "SELECT title, summary, source, quote, source_path FROM project_events WHERE id = ?1 AND project_id = 'pj_harbor'",
                    [project_event_id("plugin:t:1")],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
            })
            .unwrap();
        assert_eq!(
            (title.as_str(), src.as_str()),
            ("PRJ-9001 acceptance passed", "external_item")
        );
        assert!(summary.contains("harbor roster details"), "{summary}");
        assert!(
            quote
                .as_deref()
                .is_some_and(|q| q.contains("harbor roster details")),
            "{quote:?}"
        );
        let archive_path = std::path::PathBuf::from(source_path.expect("source_path"));
        assert!(archive_path.is_file(), "{}", archive_path.display());
        assert!(
            std::fs::read_to_string(&archive_path)
                .unwrap()
                .contains("harbor roster details")
        );
        let changes: i64 = hub
            .read(|c| {
                c.query_row(
                    "SELECT count(*) FROM change_log WHERE entity='project' AND ref='pj_harbor'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(changes, 1);

        // Idempotent: the same item again writes nothing.
        let h = hub.clone();
        let kb = kb_db.clone();
        let r = tokio::task::spawn_blocking(move || upsert_source_record(&kb, Some(&h), &item))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((r.added, r.unchanged, r.project_events), (0, 1, 0));
        assert_eq!(kb_count(&kb_db, "artifacts"), 1);
        assert_eq!(kb_count(&kb_db, "events"), 1);
        assert_eq!(kb_count(&kb_db, "claims"), 0);
    }

    #[tokio::test]
    async fn reobserved_source_revokes_projection_and_sync_never_recaptures_it() {
        let (dir, hub) = hub_with_projects().await;
        tokio::task::spawn_blocking(move || {
            let path = dir.path().join("ut-kb.sqlite");
            let mut item = work("plugin:sample", "PRJ-9001 acceptance");
            assert_eq!(upsert_source_record(&path,Some(&hub),&item).unwrap().project_events,1);
            assert_eq!(crate::kb::sync_project_events_into_kb(dir.path(), &path).unwrap().synced,0);
            let pool = ut_kb::store::ReadPool::open(&path).unwrap();
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("INSERT INTO human_overrides(target_key,target_kind,verdict) VALUES('doc:plugin:sample','artifact','noise');
              UPDATE freshness SET stale_reason='test';").unwrap();
            for n in 0..2 {
                if n==1 { item.body.push_str(" updated"); }
                let report = upsert_source_record(&path,Some(&hub),&item).unwrap();
                assert_eq!(report.unchanged,1-n);
                let docs = search::overview(&pool,AccessScope::WorkOnly).unwrap();
                assert_eq!((docs.events, docs.artifacts),(0,0));
                assert_eq!(hub.read(|c| c.query_row("SELECT count(*) FROM project_events",[],|r|r.get::<_,i64>(0))).unwrap(),0);
                assert!(conn.query_row("SELECT stale_reason IS NULL FROM freshness",[],|r|r.get::<_,bool>(0)).unwrap());
            }
            conn.execute("DELETE FROM human_overrides",[]).unwrap();
            upsert_source_record(&path,Some(&hub),&item).unwrap();
            assert_eq!(search::overview(&pool,AccessScope::WorkOnly).unwrap().events,1);
            item.body.clear();
            upsert_source_record(&path,Some(&hub),&item).unwrap();
            let visible = search::overview(&pool,AccessScope::WorkOnly).unwrap();
            assert_eq!((visible.artifacts,visible.events),(0,1));
        }).await.unwrap();
    }

    #[tokio::test]
    async fn personal_items_never_reach_work_scope_or_projects() {
        let (dir, hub) = hub_with_projects().await;
        let kb_db = dir.path().join("ut-kb.sqlite");
        let item = SourceItem {
            kind: "feishu_mail".into(),
            domain: SourceDomain::Personal,
            project_hint: Some("pj_harbor".into()),
            ..work("feishu:mail:p1", "PRJ-9001 dinner plans")
        };
        let h = hub.clone();
        let kb = kb_db.clone();
        let r = tokio::task::spawn_blocking(move || upsert_source_record(&kb, Some(&h), &item))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((r.added, r.attributed, r.project_events), (1, 0, 0));
        let pool = ut_kb::store::ReadPool::open(&kb_db).unwrap();
        assert!(
            search::search(&pool, AccessScope::WorkOnly, "roster details", None, 10, 0)
                .unwrap()
                .hits
                .is_empty()
        );
        let owner =
            search::search(&pool, AccessScope::Owner, "roster details", None, 10, 0).unwrap();
        assert_eq!(owner.hits[0].domain, "personal:mail");
        let c = pool.connection().unwrap();
        let (sens, ent): (String, Option<String>) = c
            .query_row(
                "SELECT sensitivity, entity_id FROM artifacts WHERE id='feishu:mail:p1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((sens.as_str(), ent), ("private_self", None));
        let n: i64 = hub
            .read(|c| c.query_row("SELECT count(*) FROM project_events", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(n, 0);
        assert_eq!(kb_count(&kb_db, "claims"), 0);
    }

    #[tokio::test]
    async fn changed_body_replaces_chunks_and_fts() {
        let dir = tempfile::TempDir::new().unwrap();
        let kb_db = dir.path().join("ut-kb.sqlite");
        let mut item = work("plugin:t:2", "Quay crane note");
        item.body = "alpha-token appears here".into();
        upsert_source_record(&kb_db, None, &item).unwrap();
        item.body = "bravo-token replaces it".into();
        let r = upsert_source_record(&kb_db, None, &item).unwrap();
        assert_eq!(r.updated, 1);
        let pool = ut_kb::store::ReadPool::open(&kb_db).unwrap();
        let find = |q: &str| {
            search::search(&pool, AccessScope::WorkOnly, q, None, 10, 0)
                .unwrap()
                .hits
                .len()
        };
        assert_eq!(find("alpha-token"), 0);
        assert_eq!(find("bravo-token"), 1);
        assert_eq!(kb_count(&kb_db, "chunks"), 1);
        // Unattributed work goes to work:main.
        let d: String = pool
            .connection()
            .unwrap()
            .query_row("SELECT domain FROM artifacts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(d, "work:main");
    }
}
