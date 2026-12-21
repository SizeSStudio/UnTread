//! Idempotent twelve-stage importer for legacy TS KB and migration captures.

use crate::store::{
    Store, StoreError, normalize_epoch_secs, rebuild_fts, seed_legacy_archive_freshness,
};
use crate::vault::verify_blob_bytes;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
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
    #[error("invalid vault hash: {0}")]
    InvalidVaultHash(String),
    #[error("vault hash mismatch: expected {expected}, got {actual}")]
    VaultHashMismatch { expected: String, actual: String },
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
    #[serde(default)]
    pub blobs_missing_local: u64,
    pub overrides: u64,
    pub captures: u64,
    pub project_files: u64,
    pub patrols: u64,
    pub sessions: u64,
    pub unknown_captures: u64,
    pub idempotent: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VaultVerification {
    pub verified: u64,
    pub missing_local: u64,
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
    pub fn verify_vault(
        &self,
        dest: &Store,
        vault_dir: impl AsRef<Path>,
    ) -> Result<u64, ImportError> {
        Ok(self.verify_vault_report(dest, vault_dir)?.verified)
    }

    pub fn verify_vault_into_report(
        &self,
        dest: &Store,
        vault_dir: impl AsRef<Path>,
        report: &mut ImportReport,
    ) -> Result<(), ImportError> {
        let verification = self.verify_vault_report(dest, vault_dir)?;
        report.blobs_verified = verification.verified;
        report.blobs_missing_local = verification.missing_local;
        Ok(())
    }

    pub fn verify_vault_report(
        &self,
        dest: &Store,
        vault_dir: impl AsRef<Path>,
    ) -> Result<VaultVerification, ImportError> {
        let pool = dest.read_pool()?;
        let conn = pool.connection()?;
        let mut stmt =
            conn.prepare("SELECT blob_sha256, domain FROM artifacts WHERE blob_sha256 != ''")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut verified = 0;
        let mut missing_local = 0;
        for row in rows {
            let (hash, domain) = row?;
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ImportError::InvalidVaultHash(hash));
            }
            let namespace = if domain == "study:personal" {
                "personal"
            } else {
                "work"
            };
            let path = vault_dir
                .as_ref()
                .join(namespace)
                .join(&hash[..2])
                .join(&hash);
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    // A Mac edge may not have the Vault object that remains on the VPS.
                    missing_local += 1;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            match verify_blob_bytes(&bytes, &hash) {
                Ok(_) => verified += 1,
                Err(crate::vault::VaultError::InvalidHash) => {
                    return Err(ImportError::InvalidVaultHash(hash));
                }
                Err(crate::vault::VaultError::HashMismatch { expected, actual }) => {
                    return Err(ImportError::VaultHashMismatch { expected, actual });
                }
                Err(error) => {
                    return Err(ImportError::VaultHashMismatch {
                        expected: hash,
                        actual: error.to_string(),
                    });
                }
            }
        }
        Ok(VaultVerification {
            verified,
            missing_local,
        })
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
        let mut imported_ids = Vec::new();
        dest.transaction(|tx| {
            let mut st = src
                .prepare("SELECT capture_id,source_kind,payload_json FROM captures WHERE imported_at IS NULL ORDER BY seq")
                .map_err(StoreError::from)?;
            let entries = st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
                .map_err(StoreError::from)?;
            for entry in entries {
                let (capture_id, source_kind, payload) = entry.map_err(StoreError::from)?;
                let value: Value = serde_json::from_str(&payload)
                    .map_err(|error| StoreError::Invalid(error.to_string()))?;
                self.import_payload(tx, &capture_id, &source_kind, &value, &mut report)
                    .map_err(|error| StoreError::Invalid(error.to_string()))?;
                report.captures += 1;
                // Keep the queue row for marking after the destination transaction commits.
                imported_ids.push(capture_id);
            }
            tx.execute(
                "INSERT OR REPLACE INTO meta(key,value) VALUES('migration_epoch',?)",
                [&self.migration_epoch],
            )?;
            Ok(())
        })
        .map_err(ImportError::Store)?;
        // The queue is deliberately a separate database; update it only after the imported
        // transaction commits so a failed import remains retryable.
        if let Ok(queue) = Connection::open(path) {
            for capture_id in imported_ids {
                queue.execute(
                    "UPDATE captures SET imported_at = unixepoch() WHERE capture_id = ? AND imported_at IS NULL",
                    [&capture_id],
                )?;
            }
        }
        Ok(report)
    }
    fn import_tables(
        &self,
        src: &Connection,
        tx: &rusqlite::Transaction<'_>,
        r: &mut ImportReport,
    ) -> Result<(), ImportError> {
        // 1 entities — preserve richer native ontology fields when already populated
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
                tx.execute(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES(?,?,?,?,?,?,?)
                     ON CONFLICT(id) DO UPDATE SET
                       kind=CASE WHEN entities.kind='' THEN excluded.kind ELSE entities.kind END,
                       domain=CASE WHEN entities.domain='' THEN excluded.domain ELSE entities.domain END,
                       name=CASE WHEN entities.name='' THEN excluded.name ELSE entities.name END,
                       summary=CASE WHEN entities.summary='' THEN excluded.summary ELSE entities.summary END,
                       aliases_json=CASE WHEN entities.aliases_json IN ('','[]') THEN excluded.aliases_json ELSE entities.aliases_json END,
                       updated_at=CASE WHEN excluded.updated_at > entities.updated_at THEN excluded.updated_at ELSE entities.updated_at END",
                    params![id, kind, domain, name, summary, aliases, updated],
                )?;
                r.entities += 1;
            }
        }
        // 2 artifacts
        if table_exists(src, "artifacts")? {
            let has_hash:bool=src.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('artifacts') WHERE name='content_sha256')",[],|r|r.get(0))?;
            let hash = if has_hash { "content_sha256" } else { "''" };
            let mut s=src.prepare(&format!("SELECT id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,doc_class_confidence,entity_confidence,classification_source,doc_family_id,version_rank,version_label,lifecycle_status,superseded_by,blob_key,blob_sha256,vault_status,{hash} FROM artifacts"))?;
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
                    x.get::<_, String>(23)?,
                ))
            })? {
                let v = row?;
                let mtime_secs = normalize_epoch_secs(v.9);
                tx.execute("INSERT OR REPLACE INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,doc_class_confidence,entity_confidence,classification_source,doc_family_id,version_rank,version_label,lifecycle,lifecycle_source,superseded_by,blob_key,blob_sha256,vault_status,content_sha256) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'legacy_import',?,?,?,?,?)",params![v.0,v.1,v.2,v.3,v.4,v.5,v.6,v.7,v.8,mtime_secs,v.10,v.11,v.12,v.13,v.14,v.15,v.16,v.17,v.18,v.19,v.20,v.21,v.22,v.23])?;
                r.artifacts += 1;
            }
        }
        // Preserve in-place revision metadata without remapping native row IDs.
        if table_exists(src, "artifact_versions")? {
            let mut stmt=src.prepare("SELECT artifact_id,version_no,blob_key,blob_sha256,mtime,title,pinned,created_at FROM artifact_versions")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let mtime_secs = normalize_epoch_secs(row.get::<_, i64>(4)?);
                tx.execute("INSERT INTO artifact_versions(artifact_id,version_no,blob_key,blob_sha256,mtime,title,pinned,created_at) VALUES(?,?,?,?,?,?,?,?)
                    ON CONFLICT(artifact_id,blob_sha256) DO UPDATE SET version_no=excluded.version_no,blob_key=excluded.blob_key,mtime=excluded.mtime,title=excluded.title,pinned=excluded.pinned,created_at=excluded.created_at",
                    params![row.get::<_,String>(0)?,row.get::<_,i64>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?,mtime_secs,row.get::<_,String>(5)?,row.get::<_,i64>(6)?,row.get::<_,String>(7)?])?;
            }
        }
        r.families = tx.query_row(
            "SELECT count(DISTINCT doc_family_id) FROM artifacts WHERE doc_family_id != ''",
            [],
            |x| x.get::<_, i64>(0),
        )? as u64;
        // 4 chunks, then 5 FTS rebuild below.
        // Delete existing chunks ONLY for artifacts present in the legacy source so re-ingested
        // legacy artifacts never duplicate chunks, and allocate a fresh rowid whenever a legacy
        // cid collides with a different native Rust artifact's chunk id.
        if table_exists(src, "chunks")? {
            {
                let mut art_stmt = src.prepare("SELECT DISTINCT artifact_id FROM chunks")?;
                let mut del_stmt = tx.prepare("DELETE FROM chunks WHERE artifact_id = ?")?;
                for art_id in art_stmt.query_map([], |x| x.get::<_, String>(0))? {
                    let art_id = art_id?;
                    del_stmt.execute([&art_id])?;
                }
            }
            let mut s = src.prepare(
                "SELECT cid,artifact_id,domain,entity_id,ord,heading,raw_text,est_tokens FROM chunks ORDER BY cid",
            )?;
            let mut check_id = tx.prepare("SELECT 1 FROM chunks WHERE id = ?")?;
            let mut ins_with_id = tx.prepare(
                "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES(?,?,?,?,?,?,?,?)",
            )?;
            let mut ins_auto_id = tx.prepare(
                "INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES(?,?,?,?,?,?,?)",
            )?;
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
                let id_taken = check_id.exists([v.0])?;
                if id_taken {
                    ins_auto_id.execute(params![v.1, v.2, v.3, v.4, v.5, v.6, v.7])?;
                } else {
                    ins_with_id.execute(params![v.0, v.1, v.2, v.3, v.4, v.5, v.6, v.7])?;
                }
                r.chunks += 1;
            }
        }
        // 6 events, 7 claims, 8 views — avoid overwriting native rows on numeric id collision
        if table_exists(src, "events")? {
            let mut s = src.prepare(
                "SELECT id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity FROM events ORDER BY id",
            )?;
            let mut check_ev = tx.prepare("SELECT event_key FROM events WHERE id = ?")?;
            let mut check_ev_key = tx.prepare("SELECT id FROM events WHERE event_key = ?")?;
            let mut check_ev_null = tx.prepare(
                "SELECT id FROM events WHERE event_key IS NULL AND kind=? AND domain=? AND ts=? AND agent=? AND summary=? AND artifact_id IS ? LIMIT 1",
            )?;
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
                let existing_id: Option<i64> = match v.1.as_deref() {
                    Some(k) => check_ev_key.query_row([k], |r| r.get(0)).optional()?,
                    None => check_ev_null
                        .query_row(params![v.2, v.3, v.5, v.6, v.7, v.8], |r| r.get(0))
                        .optional()?,
                };
                if let Some(target_id) = existing_id {
                    tx.execute(
                        "UPDATE events SET kind=?,domain=?,entity_id=?,ts=?,agent=?,summary=?,artifact_id=?,sensitivity=?,source_version='' WHERE id=?",
                        params![v.2, v.3, v.4, v.5, v.6, v.7, v.8, v.9, target_id],
                    )?;
                } else {
                    let occupied: Option<Option<String>> =
                        check_ev.query_row([v.0], |r| r.get(0)).optional()?;
                    let collides =
                        occupied.is_some() && (v.1.is_none() || occupied.as_ref() != Some(&v.1));
                    if collides {
                        tx.execute(
                            "INSERT INTO events(event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity) VALUES(?,?,?,?,?,?,?,?,?)",
                            params![v.1, v.2, v.3, v.4, v.5, v.6, v.7, v.8, v.9],
                        )?;
                    } else {
                        tx.execute(
                            "INSERT OR REPLACE INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity) VALUES(?,?,?,?,?,?,?,?,?,?)",
                            params![v.0, v.1, v.2, v.3, v.4, v.5, v.6, v.7, v.8, v.9],
                        )?;
                    }
                }
                r.events += 1;
            }
        }
        if table_exists(src, "claims")? {
            let mut s = src.prepare(
                "SELECT id,claim_key,domain,entity_id,topic,text,status,superseded_by,source_artifact,doc_date,confidence,sensitivity FROM claims ORDER BY id",
            )?;
            let mut check_cl = tx.prepare("SELECT claim_key FROM claims WHERE id = ?")?;
            let mut check_cl_key = tx.prepare("SELECT id FROM claims WHERE claim_key = ?")?;
            let mut check_cl_null = tx.prepare(
                "SELECT id FROM claims WHERE claim_key IS NULL AND domain=? AND topic=? AND text=? AND source_artifact IS ? AND doc_date=? LIMIT 1",
            )?;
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
                let existing_id: Option<i64> = match v.1.as_deref() {
                    Some(k) => check_cl_key.query_row([k], |r| r.get(0)).optional()?,
                    None => check_cl_null
                        .query_row(params![v.2, v.4, v.5, v.8, v.9], |r| r.get(0))
                        .optional()?,
                };
                if let Some(target_id) = existing_id {
                    tx.execute(
                        "UPDATE claims SET domain=?,entity_id=?,topic=?,text=?,status=?,superseded_by=?,source_artifact=?,doc_date=?,confidence=?,sensitivity=?,source_version='' WHERE id=?",
                        params![v.2, v.3, v.4, v.5, v.6, v.7, v.8, v.9, v.10, v.11, target_id],
                    )?;
                } else {
                    let occupied: Option<Option<String>> =
                        check_cl.query_row([v.0], |r| r.get(0)).optional()?;
                    let collides =
                        occupied.is_some() && (v.1.is_none() || occupied.as_ref() != Some(&v.1));
                    if collides {
                        tx.execute(
                            "INSERT INTO claims(claim_key,domain,entity_id,topic,text,status,superseded_by,source_artifact,doc_date,confidence,sensitivity) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                            params![v.1, v.2, v.3, v.4, v.5, v.6, v.7, v.8, v.9, v.10, v.11],
                        )?;
                    } else {
                        tx.execute(
                            "INSERT OR REPLACE INTO claims(id,claim_key,domain,entity_id,topic,text,status,superseded_by,source_artifact,doc_date,confidence,sensitivity) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                            params![v.0, v.1, v.2, v.3, v.4, v.5, v.6, v.7, v.8, v.9, v.10, v.11],
                        )?;
                    }
                }
                r.claims += 1;
            }
        }
        if table_exists(src, "views")? {
            let mut s = src.prepare(
                "SELECT id,view_key,domain,entity_id,observer,topic,text,source_artifact,sensitivity FROM views ORDER BY id",
            )?;
            let mut check_vw = tx.prepare("SELECT view_key FROM views WHERE id = ?")?;
            let mut check_vw_key = tx.prepare("SELECT id FROM views WHERE view_key = ?")?;
            let mut check_vw_null = tx.prepare(
                "SELECT id FROM views WHERE view_key IS NULL AND domain=? AND observer=? AND topic=? AND text=? AND source_artifact IS ? LIMIT 1",
            )?;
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
                let existing_id: Option<i64> = match v.1.as_deref() {
                    Some(k) => check_vw_key.query_row([k], |r| r.get(0)).optional()?,
                    None => check_vw_null
                        .query_row(params![v.2, v.4, v.5, v.6, v.7], |r| r.get(0))
                        .optional()?,
                };
                if let Some(target_id) = existing_id {
                    tx.execute(
                        "UPDATE views SET domain=?,entity_id=?,observer=?,topic=?,text=?,source_artifact=?,sensitivity=? WHERE id=?",
                        params![v.2, v.3, v.4, v.5, v.6, v.7, v.8, target_id],
                    )?;
                } else {
                    let occupied: Option<Option<String>> =
                        check_vw.query_row([v.0], |r| r.get(0)).optional()?;
                    let collides =
                        occupied.is_some() && (v.1.is_none() || occupied.as_ref() != Some(&v.1));
                    if collides {
                        tx.execute(
                            "INSERT INTO views(view_key,domain,entity_id,observer,topic,text,source_artifact,sensitivity) VALUES(?,?,?,?,?,?,?,?)",
                            params![v.1, v.2, v.3, v.4, v.5, v.6, v.7, v.8],
                        )?;
                    } else {
                        tx.execute(
                            "INSERT OR REPLACE INTO views(id,view_key,domain,entity_id,observer,topic,text,source_artifact,sensitivity) VALUES(?,?,?,?,?,?,?,?,?)",
                            params![v.0, v.1, v.2, v.3, v.4, v.5, v.6, v.7, v.8],
                        )?;
                    }
                }
                r.views += 1;
            }
        }
        // 9 relations and 10 vault metadata: import both entity-level graph_edges and doc_relations
        // so org/project/repo/person topology is never dropped when doc_relations also exists.
        if table_exists(src, "graph_edges")? {
            let mut s = src.prepare("SELECT src,dst,rel,weight FROM graph_edges")?;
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
                    "INSERT OR REPLACE INTO relations(src,dst,rel,weight,confidence) VALUES(?,?,?,?,'observed')",
                    params![v.0, v.1, v.2, v.3],
                )?;
                r.relations += 1;
            }
        }
        if table_exists(src, "doc_relations")? {
            let has_meta: bool = src.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('doc_relations') WHERE name='meta_json')",
                [],
                |row| row.get(0),
            )?;
            let has_updated: bool = src.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('doc_relations') WHERE name='updated_at')",
                [],
                |row| row.get(0),
            )?;
            let meta_col = if has_meta { "meta_json" } else { "'{}'" };
            let updated_col = if has_updated { "updated_at" } else { "''" };
            let sql = format!(
                "SELECT src_id,dst_id,rel_type,weight,{meta_col},{updated_col} FROM doc_relations"
            );
            let mut s = src.prepare(&sql)?;
            for row in s.query_map([], |x| {
                Ok((
                    x.get::<_, String>(0)?,
                    x.get::<_, String>(1)?,
                    x.get::<_, String>(2)?,
                    x.get::<_, f64>(3)?,
                    x.get::<_, String>(4)?,
                    x.get::<_, String>(5)?,
                ))
            })? {
                let v = row?;
                tx.execute(
                    "INSERT OR REPLACE INTO relations(src,dst,rel,weight,confidence,meta_json,last_seen) VALUES(?,?,?,?,'observed',?,?)",
                    params![v.0, v.1, v.2, v.3, v.4, v.5],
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
                tx.execute("INSERT INTO human_overrides(target_key,target_kind,verdict,override_lifecycle,pin_canonical,note,updated_at) VALUES(?,?,?,?,?,?,?) ON CONFLICT(target_key) DO UPDATE SET target_kind=excluded.target_kind,verdict=excluded.verdict,override_lifecycle=excluded.override_lifecycle,pin_canonical=excluded.pin_canonical,note=excluded.note,updated_at=excluded.updated_at WHERE excluded.updated_at>human_overrides.updated_at",params![v.0,v.1,v.2,v.3,v.4,v.5,v.6])?;
                r.overrides += 1;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES('migration_epoch',?)",
            [&self.migration_epoch],
        )?;
        // Re-bind claims/events whose source_version is empty or still matches an artifact's
        // previous blob_sha256 after content_sha256 backfill.
        let ver_expr = crate::search::version_sql("a");
        tx.execute(
            &format!(
                "UPDATE claims SET source_version=(SELECT {ver_expr} FROM artifacts a WHERE a.id=claims.source_artifact)
                 WHERE source_artifact IS NOT NULL AND EXISTS(
                   SELECT 1 FROM artifacts a WHERE a.id=claims.source_artifact
                   AND (claims.source_version='' OR claims.source_version IS NULL
                        OR (a.blob_sha256!='' AND claims.source_version=a.blob_sha256 AND a.content_sha256!=''))
                 )"
            ),
            [],
        )?;
        tx.execute(
            &format!(
                "UPDATE events SET source_version=(SELECT {ver_expr} FROM artifacts a WHERE a.id=events.artifact_id)
                 WHERE artifact_id IS NOT NULL AND EXISTS(
                   SELECT 1 FROM artifacts a WHERE a.id=events.artifact_id
                   AND (events.source_version='' OR events.source_version IS NULL
                        OR (a.blob_sha256!='' AND events.source_version=a.blob_sha256 AND a.content_sha256!=''))
                 )"
            ),
            [],
        )?;
        crate::curation::apply_overrides(tx, None)?;
        seed_legacy_archive_freshness(tx)?;
        rebuild_fts(tx)?;
        Ok(())
    }
    fn import_payload(
        &self,
        tx: &rusqlite::Transaction<'_>,
        capture_id: &str,
        source_kind: &str,
        value: &Value,
        r: &mut ImportReport,
    ) -> Result<(), ImportError> {
        let obj = value.as_object();
        match source_kind {
            "project_file" => {
                r.project_files += 1;
                if let Some(obj) = obj {
                    // Project file captures are observations, not authority. Preserve a safe
                    // entity breadcrumb only when the producer supplied all required fields.
                    if let (Some(id), Some(name)) = (
                        obj.get("root_path").and_then(Value::as_str),
                        obj.get("name").and_then(Value::as_str),
                    ) {
                        tx.execute(
                            "INSERT OR IGNORE INTO entities(id,kind,domain,name,summary) VALUES(?,?,?,?,?)",
                            params![format!("project:{id}"), "project", "work:project", name, ""],
                        )?;
                    }
                }
            }
            "patrol" => r.patrols += 1,
            "session" | "session_turn" => r.sessions += 1,
            "" => {}
            _ => r.unknown_captures += 1,
        }
        if let Some(obj) = obj {
            // Also accept table-shaped payloads from older capture producers.
            for (table, rows) in obj {
                let Some(rows) = rows.as_array() else {
                    continue;
                };
                for row in rows {
                    if table == "entities"
                        && let (Some(id), Some(kind), Some(domain), Some(name)) = (
                            row.get("id").and_then(Value::as_str),
                            row.get("kind").and_then(Value::as_str),
                            row.get("domain").and_then(Value::as_str),
                            row.get("name").and_then(Value::as_str),
                        )
                    {
                        tx.execute(
                            "INSERT OR REPLACE INTO entities(id,kind,domain,name,summary) VALUES(?,?,?,?,?)",
                            params![id, kind, domain, name, row.get("summary").and_then(Value::as_str).unwrap_or("")],
                        )?;
                        r.entities += 1;
                    }
                }
            }
        }
        let _ = capture_id;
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
