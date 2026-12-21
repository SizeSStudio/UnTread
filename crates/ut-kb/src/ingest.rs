//! Native, dependency-free incremental ingestion for local documents and records.

use crate::curation::apply_overrides;
use crate::model::{Lifecycle, Sensitivity};
use crate::search::estimate_tokens;
use crate::store::{Store, StoreError, index_chunk_fts, unindex_chunk_fts};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const CHUNK_TARGET: usize = 900;
const CHUNK_MIN: usize = 600;
const CHUNK_MAX: usize = 1200;

#[derive(Debug, Error)]
pub enum IngestError {
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported record: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct IngestMount {
    pub source_id: String,
    pub root: PathBuf,
    pub domain: String,
    pub entity_id: Option<String>,
    pub sensitivity: Sensitivity,
}

impl IngestMount {
    pub fn new(source_id: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        Self {
            source_id: source_id.into(),
            root: root.into(),
            domain: "work:local".into(),
            entity_id: None,
            sensitivity: Sensitivity::Standard,
        }
    }
    pub fn with_domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = domain.into();
        self
    }
    pub fn with_entity_id(mut self, entity_id: impl Into<String>) -> Self {
        let id = entity_id.into();
        self.entity_id = (!id.trim().is_empty()).then_some(id);
        self
    }
    pub fn with_sensitivity(mut self, sensitivity: Sensitivity) -> Self {
        self.sensitivity = sensitivity;
        self
    }
}

#[derive(Debug, Clone)]
pub struct IngestRecord {
    pub source_id: String,
    pub record_id: String,
    pub title: String,
    pub body: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub sensitivity: Sensitivity,
    pub kind: String,
    pub observed_at: Option<String>,
    pub event_kind: Option<String>,
}

impl IngestRecord {
    pub fn new(
        source_id: impl Into<String>,
        record_id: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            source_id: source_id.into(),
            record_id: record_id.into(),
            title: title.into(),
            body: body.into(),
            domain: "work:local".into(),
            entity_id: None,
            sensitivity: Sensitivity::Standard,
            kind: "structured_record".into(),
            observed_at: None,
            event_kind: None,
        }
    }
    pub fn with_domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = domain.into();
        self
    }
    pub fn with_entity_id(mut self, entity_id: impl Into<String>) -> Self {
        let id = entity_id.into();
        self.entity_id = (!id.trim().is_empty()).then_some(id);
        self
    }
    pub fn with_sensitivity(mut self, sensitivity: Sensitivity) -> Self {
        self.sensitivity = sensitivity;
        self
    }
    pub fn with_kind(mut self, kind: impl Into<String>) -> Self {
        self.kind = kind.into();
        self
    }
    pub fn as_event(
        mut self,
        event_kind: impl Into<String>,
        observed_at: impl Into<String>,
    ) -> Self {
        self.event_kind = Some(event_kind.into());
        self.observed_at = Some(observed_at.into());
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct IngestReport {
    pub scanned: u64,
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
    pub retired: u64,
    pub chunks_written: u64,
    pub errors: u64,
}

#[derive(Debug, Clone)]
pub struct Ingestor {
    pub migration_epoch: String,
}

impl Default for Ingestor {
    fn default() -> Self {
        Self {
            migration_epoch: "rust-v030".into(),
        }
    }
}

impl Ingestor {
    pub fn ingest_mount(
        &self,
        store: &Store,
        mount: &IngestMount,
    ) -> Result<IngestReport, IngestError> {
        ingest_mount_with_epoch(store, mount, &self.migration_epoch)
    }

    pub fn ingest_record(
        &self,
        store: &Store,
        record: &IngestRecord,
    ) -> Result<IngestReport, IngestError> {
        ingest_record_with_epoch(store, record, &self.migration_epoch)
    }
}

pub fn ingest_mount(store: &Store, mount: &IngestMount) -> Result<IngestReport, IngestError> {
    Ingestor::default().ingest_mount(store, mount)
}

pub fn ingest_record(store: &Store, record: &IngestRecord) -> Result<IngestReport, IngestError> {
    Ingestor::default().ingest_record(store, record)
}

fn ingest_mount_with_epoch(
    store: &Store,
    mount: &IngestMount,
    epoch: &str,
) -> Result<IngestReport, IngestError> {
    let mut report = IngestReport::default();
    let mut files = Vec::new();
    let mut healthy = true;
    if !mount.root.is_dir() {
        healthy = false;
        report.errors = 1;
    } else if let Err(error) = collect_files(&mount.root, &mount.root, &mut files) {
        healthy = false;
        report.errors = 1;
        let _ = error;
    }
    report.scanned = files.len() as u64;
    let seen: HashSet<String> = files
        .iter()
        .map(|file| artifact_id(&mount.source_id, &file.relative))
        .collect();
    store.transaction(|tx| {
        let now = now_string();
        if !healthy {
            tx.execute(
                "INSERT INTO freshness(id,stale_reason,migration_epoch) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET stale_reason=excluded.stale_reason, migration_epoch=excluded.migration_epoch",
                params![mount.source_id, "source_unhealthy", epoch],
            )?;
            return Ok(());
        }
        for file in files {
            let id = artifact_id(&mount.source_id, &file.relative);
            let existing: Option<bool> = tx.query_row(
                "SELECT mtime=? AND source_size=? AND content_sha256=? AND domain=? AND entity_id IS ? AND sensitivity=? AND uri=? FROM artifacts WHERE id=?",
                params![file.mtime,file.size as i64,file.sha256,mount.domain,mount.entity_id,mount.sensitivity.as_str(),file.uri,id],|r| r.get(0)).optional()?;
            let title = title_for(&file.relative, &file.text);
            let (family, version_label, version_rank) = family_metadata(&mount.source_id, &file.relative, &file.text);
            if existing == Some(true) {
                // Family keys and human decisions can change independently of the file bytes.
                tx.execute("UPDATE artifacts SET doc_family_id=?,version_label=?,version_rank=?,lifecycle='canonical', lifecycle_source='ingest',superseded_by=NULL WHERE id=?",
                    params![family,version_label,version_rank,id])?;
                report.unchanged += 1;
                continue;
            }
            let was_present = existing.is_some();
            tx.execute(
                "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,source_size,content_sha256,sensitivity,doc_class,doc_family_id,version_rank,version_label,lifecycle,lifecycle_source) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET domain=excluded.domain,entity_id=excluded.entity_id,mount_id=excluded.mount_id,uri=excluded.uri,title=excluded.title,summary=excluded.summary,mtime=excluded.mtime,source_size=excluded.source_size,content_sha256=excluded.content_sha256,sensitivity=excluded.sensitivity,doc_family_id=excluded.doc_family_id,version_rank=excluded.version_rank,version_label=excluded.version_label,lifecycle='canonical',lifecycle_source='ingest',superseded_by=NULL",
                params![id, kind_for(&file.relative), "repo_doc", mount.domain, mount.entity_id, mount.source_id, file.uri, title, summary_for(&file.text), file.mtime, file.size as i64, file.sha256, mount.sensitivity.as_str(), "research_ref", family, version_rank, version_label, Lifecycle::Canonical.as_str(), "ingest"],
            )?;
            write_chunks(tx, &id, &mount.domain, mount.entity_id.as_deref(), &file.text, &mut report)?;
            if was_present {
                report.updated += 1;
            } else {
                report.added += 1;
            }
        }
        if healthy {
            let mut old = tx.prepare(
                "SELECT id FROM artifacts WHERE mount_id=? AND lifecycle_source!='ingest_missing'",
            )?;
            let ids = old
                .query_map([mount.source_id.as_str()], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for id in ids {
                if !seen.contains(&id) {
                    tx.execute(
                        "UPDATE artifacts SET lifecycle='legacy', lifecycle_source='ingest_missing', superseded_by=NULL WHERE id=?",
                        [&id],
                    )?;
                    report.retired += 1;
                }
            }
            apply_overrides(tx, Some(&mount.source_id))?;
        }
        tx.execute(
            "INSERT INTO freshness(id,last_source_seen_at,last_ingested_at,last_successful_sync_at,last_indexed_at,stale_reason,migration_epoch) VALUES(?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET last_source_seen_at=excluded.last_source_seen_at,last_ingested_at=excluded.last_ingested_at,last_successful_sync_at=excluded.last_successful_sync_at,last_indexed_at=excluded.last_indexed_at,stale_reason=NULL,migration_epoch=excluded.migration_epoch",
            params![mount.source_id, now, now, now, now, Option::<String>::None, epoch],
        )?;
        tx.execute(
            "INSERT INTO source_cursors(source_ref,cursor,observed_at) VALUES(?,?,?) ON CONFLICT(source_ref) DO UPDATE SET cursor=excluded.cursor,observed_at=excluded.observed_at",
            params![mount.source_id, now, now],
        )?;
        Ok(())
    })?;
    Ok(report)
}

fn ingest_record_with_epoch(
    store: &Store,
    record: &IngestRecord,
    epoch: &str,
) -> Result<IngestReport, IngestError> {
    if record.record_id.is_empty()
        || record.title.trim().is_empty()
        || record.body.trim().is_empty()
    {
        return Err(IngestError::Invalid(
            "record requires id, title and body".into(),
        ));
    }
    let mut report = IngestReport {
        scanned: 1,
        ..Default::default()
    };
    let id = artifact_id(&record.source_id, &record.record_id);
    let hash = sha256(&record.body);
    store.transaction(|tx| {
        let old: Option<bool> = tx
            .query_row("SELECT content_sha256=? AND title=? AND kind=? AND sensitivity=? AND domain=? AND entity_id IS ? FROM artifacts WHERE id=?", params![hash,record.title,record.kind,record.sensitivity.as_str(),record.domain,record.entity_id,id], |row| row.get(0))
            .optional()?;
        if old == Some(true) {
            report.unchanged = 1;
        } else {
            let changed = old.is_some();
            tx.execute(
                "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,source_size,content_sha256,sensitivity,doc_class,doc_family_id,version_rank,version_label,lifecycle,lifecycle_source) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET kind=excluded.kind,domain=excluded.domain,entity_id=excluded.entity_id,uri=excluded.uri,title=excluded.title,summary=excluded.summary,mtime=excluded.mtime,source_size=excluded.source_size,content_sha256=excluded.content_sha256,sensitivity=excluded.sensitivity,doc_family_id=excluded.doc_family_id,version_rank=excluded.version_rank,version_label=excluded.version_label,lifecycle='canonical',lifecycle_source='ingest',superseded_by=NULL",
                params![id, record.kind, "structured", record.domain, record.entity_id, record.source_id, format!("record://{}/{}", record.source_id, record.record_id), record.title, summary_for(&record.body), unixepoch(), record.body.len() as i64, hash, record.sensitivity.as_str(), "structured", family_id(&record.source_id, &record.record_id), "{}", version_label(&record.body), Lifecycle::Canonical.as_str(), "ingest"],
            )?;
            write_chunks(tx, &id, &record.domain, record.entity_id.as_deref(), &record.body, &mut report)?;
            if changed { report.updated = 1; } else { report.added = 1; }
        }
        crate::curation::apply_record_override(tx, &id)?;
        let event_key = format!("{}:{}", record.source_id, record.record_id);
        if let Some(event_kind) = &record.event_kind {
            tx.execute(
                "INSERT INTO events(event_key,kind,domain,entity_id,ts,summary,artifact_id,sensitivity,source_version) VALUES(?,?,?,?,?,?,?,?,?)
                 ON CONFLICT(event_key) DO UPDATE SET kind=excluded.kind,domain=excluded.domain,entity_id=excluded.entity_id,ts=excluded.ts,summary=excluded.summary,
                 artifact_id=excluded.artifact_id,sensitivity=excluded.sensitivity,source_version=excluded.source_version",
                params![event_key, event_kind,record.domain,record.entity_id,record.observed_at.as_deref().unwrap_or(""),record.title,id,record.sensitivity.as_str(),hash],
            )?;
        } else {
            tx.execute("DELETE FROM events WHERE event_key=? AND artifact_id=?",params![event_key,id])?;
        }
        let now = now_string();
        tx.execute(
            "INSERT INTO freshness(id,last_source_seen_at,last_ingested_at,last_successful_sync_at,last_indexed_at,stale_reason,migration_epoch) VALUES(?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET last_source_seen_at=excluded.last_source_seen_at,last_ingested_at=excluded.last_ingested_at,last_successful_sync_at=excluded.last_successful_sync_at,last_indexed_at=excluded.last_indexed_at,stale_reason=NULL,migration_epoch=excluded.migration_epoch",
            params![record.source_id, now, now, now, now, Option::<String>::None, epoch],
        )?;
        tx.execute(
            "INSERT INTO source_cursors(source_ref,cursor,observed_at) VALUES(?,?,?) ON CONFLICT(source_ref) DO UPDATE SET cursor=excluded.cursor,observed_at=excluded.observed_at",
            params![record.source_id, now, now],
        )?;
        Ok(())
    })?;
    Ok(report)
}

#[derive(Debug)]
struct FileDoc {
    relative: String,
    uri: String,
    text: String,
    size: u64,
    mtime: i64,
    sha256: String,
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<FileDoc>) -> Result<(), std::io::Error> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || matches!(name.as_str(), "node_modules" | "target" | "dist") {
            continue;
        }
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            collect_files(root, &path, out)?;
            continue;
        }
        if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES || !supported(&path) {
            continue;
        }
        let bytes = fs::read(&path)?;
        if bytes.contains(&0) {
            continue;
        }
        let text = match String::from_utf8(bytes.clone()) {
            Ok(text) => text,
            Err(_) => continue,
        };
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let mtime = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_secs() as i64);
        out.push(FileDoc {
            relative,
            uri: format!("file://{}", path.display()),
            size: metadata.len(),
            mtime,
            sha256: sha256_bytes(&bytes),
            text,
        });
    }
    Ok(())
}

fn supported(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some(
            "md" | "markdown"
                | "txt"
                | "yaml"
                | "yml"
                | "toml"
                | "json"
                | "rs"
                | "ts"
                | "tsx"
                | "js"
        )
    )
}

fn write_chunks(
    tx: &rusqlite::Transaction<'_>,
    artifact_id: &str,
    domain: &str,
    entity_id: Option<&str>,
    text: &str,
    report: &mut IngestReport,
) -> Result<(), StoreError> {
    let old_chunks: Vec<(i64, String, String)> = {
        let mut stmt =
            tx.prepare("SELECT id, heading, raw_text FROM chunks WHERE artifact_id=?")?;
        stmt.query_map([artifact_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (id, heading, raw_text) in &old_chunks {
        unindex_chunk_fts(tx, *id, heading, raw_text)?;
    }
    tx.execute("DELETE FROM chunks WHERE artifact_id=?", [artifact_id])?;
    for (ordinal, (heading, body)) in split_document(text).into_iter().enumerate() {
        tx.execute(
            "INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES(?,?,?,?,?,?,?)",
            params![
                artifact_id,
                domain,
                entity_id,
                ordinal as i64,
                heading,
                body,
                estimate_tokens(&body)
            ],
        )?;
        let rowid = tx.last_insert_rowid();
        index_chunk_fts(tx, rowid, &heading, &body)?;
        report.chunks_written += 1;
    }
    Ok(())
}

/// Splits a document into `(heading, body)` chunks the way every ingest path does (`#`–`###` headings,
/// paragraphs packed to ~900 chars). Public so record writers outside this crate chunk identically.
pub fn split_document(text: &str) -> Vec<(String, String)> {
    let mut sections = Vec::new();
    let mut heading = String::new();
    let mut body = String::new();
    for line in text.lines() {
        let is_heading = line.starts_with('#')
            && line.chars().take_while(|ch| *ch == '#').count() <= 3
            && line.chars().nth(1).is_some_and(|ch| ch == ' ');
        if is_heading {
            if !body.trim().is_empty() {
                sections.extend(split_section(&heading, &body));
                body.clear();
            }
            heading = line.trim_start_matches('#').trim().to_owned();
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }
    if !body.trim().is_empty() {
        sections.extend(split_section(&heading, &body));
    }
    if sections.is_empty() && !text.trim().is_empty() {
        sections.extend(split_section("", text));
    }
    sections
}

fn split_section(heading: &str, body: &str) -> Vec<(String, String)> {
    let paragraphs: Vec<&str> = body
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let mut chunks = Vec::new();
    let mut current = String::new();
    for paragraph in paragraphs {
        let candidate_len = current.chars().count()
            + paragraph.chars().count()
            + usize::from(!current.is_empty()) * 2;
        if !current.is_empty() && candidate_len > CHUNK_TARGET {
            chunks.push((heading.to_owned(), current.trim().to_owned()));
            current.clear();
        }
        if paragraph.chars().count() > CHUNK_MAX {
            let mut part = String::new();
            for ch in paragraph.chars() {
                part.push(ch);
                if part.chars().count() >= CHUNK_MIN {
                    chunks.push((heading.to_owned(), part.trim().to_owned()));
                    part.clear();
                }
            }
            if !part.trim().is_empty() {
                current.push_str(part.trim());
            }
        } else {
            if !current.is_empty() {
                current.push_str("\n\n");
            }
            current.push_str(paragraph);
        }
    }
    if !current.trim().is_empty() {
        chunks.push((heading.to_owned(), current.trim().to_owned()));
    }
    chunks
}

fn title_for(path: &str, text: &str) -> String {
    text.lines()
        .find_map(|line| line.strip_prefix("# ").map(str::trim))
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            Path::new(path).file_stem().map_or_else(
                || path.to_owned(),
                |stem| stem.to_string_lossy().into_owned(),
            )
        })
}

fn summary_for(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .chars()
        .take(280)
        .collect()
}

fn version_label(text: &str) -> String {
    text.lines()
        .find(|line| line.to_ascii_lowercase().contains("version") || line.contains("版本"))
        .unwrap_or("")
        .chars()
        .take(80)
        .collect()
}

fn kind_for(path: &str) -> &'static str {
    if path.ends_with(".md") || path.ends_with(".markdown") {
        "markdown"
    } else {
        "text"
    }
}

fn family_metadata(source: &str, path: &str, text: &str) -> (String, String, String) {
    let stem = Path::new(path).file_stem().map_or_else(
        || path.to_owned(),
        |value| value.to_string_lossy().into_owned(),
    );
    let file = Path::new(path);
    let directory = file.parent().and_then(Path::to_str).unwrap_or("");
    let extension = file.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    let family = format!(
        "family:{}",
        sha256(&format!(
            "{source}\0{directory}\0{}\0{extension}",
            normalize_stem(&stem)
        ))
    );
    let label = version_label(text);
    let rank = label
        .split(|ch: char| !ch.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .take(3)
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect::<Vec<_>>();
    let version_rank = serde_json::json!({
        "major": rank.first().copied().unwrap_or(0),
        "minor": rank.get(1).copied().unwrap_or(0),
        "patch": rank.get(2).copied().unwrap_or(0),
    })
    .to_string();
    (family, label, version_rank)
}

fn family_id(source: &str, path: &str) -> String {
    artifact_id(source, path)
}

fn normalize_stem(stem: &str) -> String {
    let mut normalized = stem.to_owned();
    for suffix in ["-draft", "-final", "-最新", "_draft", "_final"] {
        normalized = normalized.trim_end_matches(suffix).to_owned();
    }
    if normalized.is_empty() {
        stem.to_owned()
    } else {
        normalized
    }
}

fn artifact_id(source: &str, key: &str) -> String {
    format!("ingest:{}:{}", source, sha256(key).get(..24).unwrap_or(""))
}

fn sha256(value: &str) -> String {
    sha256_bytes(value.as_bytes())
}

fn sha256_bytes(value: &[u8]) -> String {
    hex::encode(Sha256::digest(value))
}

fn now_string() -> String {
    unixepoch().to_string()
}

fn unixepoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{browse, search};
    use crate::{AccessScope, Store};
    use tempfile::TempDir;

    #[test]
    fn splits_headings_and_uses_cjk_tokens() {
        let chunks = split_document("# 设计\n\n中文方案可检索");
        assert_eq!(chunks[0].0, "设计");
        assert!(crate::search::cjk_tokens(&chunks[0].1).contains(&"中文".to_owned()));
    }

    #[test]
    fn mount_is_idempotent_and_scope_safe() {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("docs");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("work.md"), "# 工作\n\n中文方案").unwrap();
        let store = Store::create(dir.path().join("kb.sqlite")).unwrap();
        let report = ingest_mount(
            &store,
            &IngestMount::new("docs", &source).with_domain("work:demo"),
        )
        .unwrap();
        assert_eq!(report.added, 1);
        let again = ingest_mount(
            &store,
            &IngestMount::new("docs", &source).with_domain("work:demo"),
        )
        .unwrap();
        assert_eq!(again.unchanged, 1);
        fs::write(source.join("work.md"), "# 工作\n\n中文方案已经更新").unwrap();
        let changed = ingest_mount(
            &store,
            &IngestMount::new("docs", &source).with_domain("work:demo"),
        )
        .unwrap();
        assert_eq!(changed.updated, 1);
        let pool = store.read_pool().unwrap();
        assert!(
            !search(&pool, AccessScope::WorkOnly, "中文方案更新", None, 10, 0)
                .unwrap()
                .hits
                .is_empty()
        );
        assert_eq!(
            browse(&pool, AccessScope::WorkOnly, None, None, None, None, 10)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn unhealthy_mount_does_not_retire_existing_documents() {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("docs");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("kept.md"), "# 保留\n\n健康内容").unwrap();
        let store = Store::create(dir.path().join("kb.sqlite")).unwrap();
        ingest_mount(&store, &IngestMount::new("docs", &source)).unwrap();
        fs::remove_dir_all(&source).unwrap();
        let report = ingest_mount(&store, &IngestMount::new("docs", &source)).unwrap();
        assert_eq!(report.errors, 1);
        let pool = store.read_pool().unwrap();
        assert_eq!(
            browse(&pool, AccessScope::Owner, None, None, None, None, 10)
                .unwrap()
                .len(),
            1
        );
        let freshness: String = pool
            .with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT stale_reason FROM freshness WHERE id='docs'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(freshness, "source_unhealthy");
    }

    #[test]
    fn structured_records_are_idempotent_and_private_isolated() {
        let dir = TempDir::new().unwrap();
        let store = Store::create(dir.path().join("kb.sqlite")).unwrap();
        let record = IngestRecord::new("events", "evt-1", "决定", "中文巡检结论")
            .with_domain("work:demo")
            .as_event("decision", "2026-12-13");
        assert_eq!(ingest_record(&store, &record).unwrap().added, 1);
        assert_eq!(ingest_record(&store, &record).unwrap().unchanged, 1);
        let private = IngestRecord::new("private", "self-1", "私密记录", "出生信息")
            .with_domain("work:demo")
            .with_sensitivity(Sensitivity::PrivateSelf);
        ingest_record(&store, &private).unwrap();
        let pool = store.read_pool().unwrap();
        assert!(
            search(&pool, AccessScope::WorkOnly, "出生信息", None, 10, 0)
                .unwrap()
                .hits
                .is_empty()
        );
        assert!(
            !search(&pool, AccessScope::WorkOnly, "中文巡检", None, 10, 0)
                .unwrap()
                .hits
                .is_empty()
        );
    }

    #[test]
    fn ingest_record_updates_fts_incrementally_without_full_rebuild_and_links_entity_id() {
        let dir = TempDir::new().unwrap();
        let store = Store::create(dir.path().join("kb.sqlite")).unwrap();

        // Insert a sentinel entry directly into chunks_fts (no matching chunks row).
        // A full `rebuild_fts` would wipe it via delete-all; incremental FTS leaves it intact.
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO chunks_fts(rowid, heading_tok, body_tok) VALUES(999999, '', 'sentinelftsguard')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let mut rec = IngestRecord::new(
            "hub:project_events",
            "pe-1",
            "初版标题",
            "alphaunique 初版正文",
        )
        .with_domain("work:project:untread")
        .with_entity_id("ent:proj:untread")
        .as_event("decision", "2026-12-21T03:00:00Z");
        assert_eq!(ingest_record(&store, &rec).unwrap().added, 1);

        let pool = store.read_pool().unwrap();
        let sentinel_count = || -> i64 {
            pool.with_connection(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH '\"sentinelftsguard\"'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
        };
        assert_eq!(
            sentinel_count(),
            1,
            "ingest_record must not trigger full rebuild_fts"
        );
        assert_eq!(
            search(&pool, AccessScope::WorkOnly, "alphaunique", None, 10, 0)
                .unwrap()
                .hits
                .len(),
            1
        );

        // Verify entity_id persisted across artifacts, chunks, and events.
        pool.with_connection(|c| {
            let art_e: Option<String> = c.query_row(
                "SELECT entity_id FROM artifacts WHERE mount_id='hub:project_events'",
                [],
                |r| r.get(0),
            )?;
            let ch_e: Option<String> = c.query_row(
                "SELECT entity_id FROM chunks WHERE domain='work:project:untread'",
                [],
                |r| r.get(0),
            )?;
            let ev_e: Option<String> = c.query_row(
                "SELECT entity_id FROM events WHERE event_key='hub:project_events:pe-1'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(art_e.as_deref(), Some("ent:proj:untread"));
            assert_eq!(ch_e.as_deref(), Some("ent:proj:untread"));
            assert_eq!(ev_e.as_deref(), Some("ent:proj:untread"));
            Ok(())
        })
        .unwrap();

        // Update record body -> old token unindexed, new token indexed, sentinel untouched.
        rec.body = "bravounique 更新正文".into();
        assert_eq!(ingest_record(&store, &rec).unwrap().updated, 1);
        assert_eq!(sentinel_count(), 1);
        assert!(
            search(&pool, AccessScope::WorkOnly, "alphaunique", None, 10, 0)
                .unwrap()
                .hits
                .is_empty()
        );
        assert_eq!(
            search(&pool, AccessScope::WorkOnly, "bravounique", None, 10, 0)
                .unwrap()
                .hits
                .len(),
            1
        );
    }
}
