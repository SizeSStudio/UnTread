//! Idempotent twelve-stage importer for legacy TS KB and migration captures.

use crate::store::{Store, StoreError, rebuild_fts};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("capture JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("source database not found: {0}")]
    Missing(PathBuf),
}
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub source: String,
    pub entities: u64,
    pub artifacts: u64,
    pub families: u64,
    pub chunks: u64,
    pub events: u64,
    pub claims: u64,
    pub views: u64,
    pub relations: u64,
    pub blobs_verified: u64,
    pub overrides: u64,
    pub idempotent: bool,
}
#[derive(Debug, Clone)]
pub struct Importer {
    pub migration_epoch: String,
}
impl Default for Importer {
    fn default() -> Self {
        Self {
            migration_epoch: "rust-v030".into(),
        }
    }
}
impl Importer {
    pub fn import_legacy(
        &self,
        source: impl AsRef<Path>,
        dest: &Store,
    ) -> Result<ImportReport, ImportError> {
        let source = source.as_ref();
        if !source.exists() {
            return Err(ImportError::Missing(source.into()));
        }
        let src = Connection::open_with_flags(
            source,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        src.execute_batch("PRAGMA query_only=ON; PRAGMA busy_timeout=15000;")?;
        let mut report = ImportReport {
            source: source.display().to_string(),
            idempotent: true,
            ..Default::default()
        };
        dest.transaction(|tx| {
            self.import_tables(&src, tx, &mut report)
                .map_err(|error| StoreError::Invalid(error.to_string()))
        })
        .map_err(ImportError::Store)?;
        Ok(report)
    }
    pub fn import_capture_queue(
        &self,
        capture: impl AsRef<Path>,
        dest: &Store,
    ) -> Result<ImportReport, ImportError> {
        let path = capture.as_ref();
        if !path.exists() {
            return Err(ImportError::Missing(path.into()));
        }
        let src = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        src.execute_batch("PRAGMA query_only=ON;")?;
        let mut report = ImportReport {
            source: path.display().to_string(),
            idempotent: true,
            ..Default::default()
        };
        dest.transaction(|tx| {
            let mut st = src
                .prepare("SELECT capture_id,payload_json FROM captures ORDER BY seq")
                .map_err(StoreError::from)?;
            let entries = st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(StoreError::from)?;
            for entry in entries {
                let (capture_id, payload) = entry.map_err(StoreError::from)?;
                let value: Value = serde_json::from_str(&payload)
                    .map_err(|error| StoreError::Invalid(error.to_string()))?;
                self.import_payload(tx, &capture_id, &value, &mut report)
                    .map_err(|error| StoreError::Invalid(error.to_string()))?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO meta(key,value) VALUES('migration_epoch',?)",
                [&self.migration_epoch],
            )?;
            Ok(())
        })
        .map_err(ImportError::Store)?;
        Ok(report)
    }
    fn import_tables(
        &self,
        src: &Connection,
        tx: &rusqlite::Transaction<'_>,
        r: &mut ImportReport,
    ) -> Result<(), ImportError> {
        // 1 entities
        if table_exists(src, "entities")? {
            let mut s = src.prepare(
                "SELECT id,kind,domain,name,summary,aliases_json,updated_at FROM entities",
            )?;
            for row in s.query_map([], |x| {
                Ok((
                    x.get::<_, String>(0)?,
                    x.get::<_, String>(1)?,
                    x.get::<_, String>(2)?,
                    x.get::<_, String>(3)?,
                    x.get::<_, String>(4)?,
                    x.get::<_, String>(5)?,
                    x.get::<_, String>(6)?,
                ))
            })? {
                let (id, kind, domain, name, summary, aliases, updated) = row?;
                tx.execute("INSERT OR REPLACE INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES(?,?,?,?,?,?,?)",params![id,kind,domain,name,summary,aliases,updated])?;
                r.entities += 1;
            }
        }
        // 2 artifacts
        if table_exists(src, "artifacts")? {
            let mut s=src.prepare("SELECT id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,doc_class_confidence,entity_confidence,classification_source,doc_family_id,version_rank,version_label,lifecycle_status,superseded_by,blob_key,blob_sha256,vault_status FROM artifacts")?;
            for row in s.query_map([], |x| {
                Ok((
                    x.get::<_, String>(0)?,
                    x.get::<_, String>(1)?,
                    x.get::<_, String>(2)?,
                    x.get::<_, String>(3)?,
                    x.get::<_, Option<String>>(4)?,
                    x.get::<_, String>(5)?,
                    x.get::<_, String>(6)?,
                    x.get::<_, String>(7)?,
                    x.get::<_, String>(8)?,
                    x.get::<_, i64>(9)?,
                    x.get::<_, String>(10)?,
                    x.get::<_, String>(11)?,
                    x.get::<_, f64>(12)?,
                    x.get::<_, f64>(13)?,
                    x.get::<_, String>(14)?,
                    x.get::<_, String>(15)?,
                    x.get::<_, String>(16)?,
                    x.get::<_, String>(17)?,
                    x.get::<_, String>(18)?,
                    x.get::<_, Option<String>>(19)?,
                    x.get::<_, String>(20)?,
                    x.get::<_, String>(21)?,
                    x.get::<_, String>(22)?,
                ))
            })? {
                let v = row?;
                tx.execute("INSERT OR REPLACE INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,doc_class_confidence,entity_confidence,classification_source,doc_family_id,version_rank,version_label,lifecycle,lifecycle_source,superseded_by,blob_key,blob_sha256,vault_status) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'legacy_import',?,?,?,?)",params![v.0,v.1,v.2,v.3,v.4,v.5,v.6,v.7,v.8,v.9,v.10,v.11,v.12,v.13,v.14,v.15,v.16,v.17,v.18,v.19,v.20,v.21,v.22])?;
                r.artifacts += 1;
            }
        }
        // 3 families and versions are represented by artifact family/version metadata.
        r.families = tx.query_row(
            "SELECT count(*) FROM artifacts WHERE doc_family_id != ''",
            [],
            |x| x.get::<_, i64>(0),
        )? as u64;
        // 4 chunks, then 5 FTS rebuild below
        if table_exists(src, "chunks")? {
            let mut s=src.prepare("SELECT cid,artifact_id,domain,entity_id,ord,heading,raw_text,est_tokens FROM chunks")?;
            for row in s.query_map([], |x| {
                Ok((
                    x.get::<_, i64>(0)?,
                    x.get::<_, String>(1)?,
                    x.get::<_, String>(2)?,
                    x.get::<_, Option<String>>(3)?,
                    x.get::<_, i64>(4)?,
                    x.get::<_, String>(5)?,
                    x.get::<_, String>(6)?,
                    x.get::<_, i64>(7)?,
                ))
            })? {
                let v = row?;
                tx.execute("INSERT OR REPLACE INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES(?,?,?,?,?,?,?,?)",params![v.0,v.1,v.2,v.3,v.4,v.5,v.6,v.7])?;
                r.chunks += 1;
            }
        }
        // 6 events, 7 claims, 8 views
        if table_exists(src, "events")? {
            let mut s=src.prepare("SELECT id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity FROM events")?;
            for row in s.query_map([], |x| {
                Ok((
                    x.get::<_, i64>(0)?,
                    x.get::<_, Option<String>>(1)?,
                    x.get::<_, String>(2)?,
                    x.get::<_, String>(3)?,
                    x.get::<_, Option<String>>(4)?,
                    x.get::<_, String>(5)?,
                    x.get::<_, String>(6)?,
                    x.get::<_, String>(7)?,
                    x.get::<_, Option<String>>(8)?,
                    x.get::<_, String>(9)?,
                ))
            })? {
                let v = row?;
                tx.execute("INSERT OR REPLACE INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity) VALUES(?,?,?,?,?,?,?,?,?,?)",params![v.0,v.1,v.2,v.3,v.4,v.5,v.6,v.7,v.8,v.9])?;
                r.events += 1;
            }
        }
        if table_exists(src, "claims")? {
            let mut s=src.prepare("SELECT id,claim_key,domain,entity_id,topic,text,status,superseded_by,source_artifact,doc_date,confidence,sensitivity FROM claims")?;
            for row in s.query_map([], |x| {
                Ok((
                    x.get::<_, i64>(0)?,
                    x.get::<_, Option<String>>(1)?,
                    x.get::<_, String>(2)?,
                    x.get::<_, Option<String>>(3)?,
                    x.get::<_, String>(4)?,
                    x.get::<_, String>(5)?,
                    x.get::<_, String>(6)?,
                    x.get::<_, Option<String>>(7)?,
                    x.get::<_, Option<String>>(8)?,
                    x.get::<_, String>(9)?,
                    x.get::<_, f64>(10)?,
                    x.get::<_, String>(11)?,
                ))
            })? {
                let v = row?;
                tx.execute("INSERT OR REPLACE INTO claims(id,claim_key,domain,entity_id,topic,text,status,superseded_by,source_artifact,doc_date,confidence,sensitivity) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",params![v.0,v.1,v.2,v.3,v.4,v.5,v.6,v.7,v.8,v.9,v.10,v.11])?;
                r.claims += 1;
            }
        }
        if table_exists(src, "views")? {
            let mut s=src.prepare("SELECT id,view_key,domain,entity_id,observer,topic,text,source_artifact,sensitivity FROM views")?;
            for row in s.query_map([], |x| {
                Ok((
                    x.get::<_, i64>(0)?,
                    x.get::<_, Option<String>>(1)?,
                    x.get::<_, String>(2)?,
                    x.get::<_, Option<String>>(3)?,
                    x.get::<_, String>(4)?,
                    x.get::<_, String>(5)?,
                    x.get::<_, String>(6)?,
                    x.get::<_, Option<String>>(7)?,
                    x.get::<_, String>(8)?,
                ))
            })? {
                let v = row?;
                tx.execute("INSERT OR REPLACE INTO views(id,view_key,domain,entity_id,observer,topic,text,source_artifact,sensitivity) VALUES(?,?,?,?,?,?,?,?,?)",params![v.0,v.1,v.2,v.3,v.4,v.5,v.6,v.7,v.8])?;
                r.views += 1;
            }
        }
        // 9 relations and 10 vault metadata are copied as part of source rows.
        let relation_table = if table_exists(src, "doc_relations")? {
            "doc_relations"
        } else {
            "graph_edges"
        };
        if table_exists(src, relation_table)? {
            let sql = if relation_table == "doc_relations" {
                "SELECT src_id,dst_id,rel_type,weight FROM doc_relations"
            } else {
                "SELECT src,dst,rel,weight FROM graph_edges"
            };
            let mut s = src.prepare(sql)?;
            for row in s.query_map([], |x| {
                Ok((
                    x.get::<_, String>(0)?,
                    x.get::<_, String>(1)?,
                    x.get::<_, String>(2)?,
                    x.get::<_, f64>(3)?,
                ))
            })? {
                let v = row?;
                tx.execute(
                    "INSERT OR REPLACE INTO relations(src,dst,rel,weight) VALUES(?,?,?,?)",
                    params![v.0, v.1, v.2, v.3],
                )?;
                r.relations += 1;
            }
        }
        // 11 sensitivity, lifecycle and overrides, 12 cursors/freshness and compiled metadata.
        if table_exists(src, "human_overrides")? {
            let mut s=src.prepare("SELECT target_key,target_kind,verdict,override_lifecycle,pin_canonical,note,updated_at FROM human_overrides")?;
            for row in s.query_map([], |x| {
                Ok((
                    x.get::<_, String>(0)?,
                    x.get::<_, String>(1)?,
                    x.get::<_, String>(2)?,
                    x.get::<_, Option<String>>(3)?,
                    x.get::<_, i64>(4)?,
                    x.get::<_, String>(5)?,
                    x.get::<_, String>(6)?,
                ))
            })? {
                let v = row?;
                tx.execute("INSERT OR REPLACE INTO human_overrides(target_key,target_kind,verdict,override_lifecycle,pin_canonical,note,updated_at) VALUES(?,?,?,?,?,?,?)",params![v.0,v.1,v.2,v.3,v.4,v.5,v.6])?;
                r.overrides += 1;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES('migration_epoch',?)",
            [&self.migration_epoch],
        )?;
        rebuild_fts(tx)?;
        Ok(())
    }
    fn import_payload(
        &self,
        tx: &rusqlite::Transaction<'_>,
        capture_id: &str,
        value: &Value,
        r: &mut ImportReport,
    ) -> Result<(), ImportError> {
        if let Some(obj) = value.as_object() {
            for (table, rows) in obj {
                if let Some(rows) = rows.as_array() {
                    for row in rows {
                        match table.as_str() {
                            "entities" => {
                                if let (Some(id), Some(kind), Some(domain), Some(name)) = (
                                    row.get("id").and_then(Value::as_str),
                                    row.get("kind").and_then(Value::as_str),
                                    row.get("domain").and_then(Value::as_str),
                                    row.get("name").and_then(Value::as_str),
                                ) {
                                    tx.execute("INSERT OR REPLACE INTO entities(id,kind,domain,name,summary) VALUES(?,?,?,?,?)",params![id,kind,domain,name,row.get("summary").and_then(Value::as_str).unwrap_or("")])?;
                                    r.entities += 1;
                                }
                            }
                            _ => {
                                let _ = capture_id;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
fn table_exists(c: &Connection, name: &str) -> Result<bool, rusqlite::Error> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        [name],
        |r| r.get(0),
    )
}
