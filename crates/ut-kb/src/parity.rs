//! Structural parity checks between a legacy TS database and native storage.

use crate::model::AccessScope;
use crate::search::{browse, evidence_bundle, search};
use crate::store::{ReadPool, StoreError};
use crate::vault::verify_blob_bytes;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ParityError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("search: {0}")]
    Search(String),
    #[error("legacy database not found: {0}")]
    Missing(String),
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ParityCounts {
    pub entities: u64,
    pub artifacts: u64,
    pub chunks: u64,
    pub events: u64,
    pub claims: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ParityReport {
    pub legacy: ParityCounts,
    pub native: ParityCounts,
    pub counts_match: bool,
    pub lifecycle_match: bool,
    pub vault_hashes_match: bool,
    #[serde(default)]
    pub vault_blobs_verified_local: u64,
    #[serde(default)]
    pub vault_blobs_missing_local: u64,
    pub private_self_work_only_zero: bool,
    pub zero_hit_differences: Vec<String>,
    #[serde(default)]
    pub positive_probes: usize,
    #[serde(default)]
    pub positive_misses: usize,
}

fn count(c: &Connection, table: &str) -> Result<u64, rusqlite::Error> {
    Ok(
        c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
            r.get::<_, i64>(0)
        })? as u64,
    )
}
fn counts(c: &Connection, chunks_table: &str) -> Result<ParityCounts, rusqlite::Error> {
    Ok(ParityCounts {
        entities: count(c, "entities")?,
        artifacts: count(c, "artifacts")?,
        chunks: count(c, chunks_table)?,
        events: count(c, "events")?,
        claims: count(c, "claims")?,
    })
}
fn open_legacy(path: &Path) -> Result<Connection, ParityError> {
    if !path.exists() {
        return Err(ParityError::Missing(path.display().to_string()));
    }
    let c = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    c.execute_batch("PRAGMA query_only=ON;")?;
    Ok(c)
}
pub fn compare(
    legacy_path: impl AsRef<Path>,
    native: &ReadPool,
) -> Result<ParityReport, ParityError> {
    compare_with_vault(legacy_path, native, None)
}

pub fn compare_with_vault(
    legacy_path: impl AsRef<Path>,
    native: &ReadPool,
    vault_dir: Option<&Path>,
) -> Result<ParityReport, ParityError> {
    let legacy = open_legacy(legacy_path.as_ref())?;
    let native_conn = native.connection()?;
    let old = counts(&legacy, "chunks")?;
    let new = counts(&native_conn, "chunks")?;
    let identities = |conn: &Connection,
                      field: &str|
     -> rusqlite::Result<Vec<(String, String, Option<String>)>> {
        conn.prepare(&format!(
            "SELECT id,{field},superseded_by FROM artifacts ORDER BY id"
        ))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect()
    };
    let lifecycle_match =
        identities(&legacy, "lifecycle_status")? == identities(&native_conn, "lifecycle")?;
    let private_self_work_only_zero = work_only_has_no_private_hits(native)?;
    let vault_hashes_match = compare_vault_hashes(&legacy, &native_conn)?;
    let (vault_blobs_verified_local, vault_blobs_missing_local, vault_files_match) = vault_dir
        .map_or(Ok((0, 0, true)), |dir| {
            verify_vault_files(&native_conn, dir)
        })?;
    let (positive_probes, positive_misses) = positive_probes(&legacy, &native_conn)?;
    let mut zero_hit_differences = compare_zero_hit_queries(&legacy, &native_conn)?;
    // The existing CLI gates on this list. Do not print corpus terms or paths in diagnostics.
    if positive_misses > 0 {
        zero_hit_differences.push(format!("missing_expected_hits:{positive_misses}"));
    }
    Ok(ParityReport {
        counts_match: old == new,
        legacy: old,
        native: new,
        lifecycle_match,
        vault_hashes_match: vault_hashes_match && vault_files_match,
        vault_blobs_verified_local,
        vault_blobs_missing_local,
        private_self_work_only_zero,
        zero_hit_differences,
        positive_probes,
        positive_misses,
    })
}

fn compare_vault_hashes(legacy: &Connection, native: &Connection) -> Result<bool, rusqlite::Error> {
    let mut old = legacy
        .prepare("SELECT id,blob_sha256 FROM artifacts WHERE blob_sha256 != '' ORDER BY id")?;
    let old_rows = old
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut new = native
        .prepare("SELECT id,blob_sha256 FROM artifacts WHERE blob_sha256 != '' ORDER BY id")?;
    let new_rows = new
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(old_rows == new_rows)
}

fn verify_vault_files(
    native: &Connection,
    vault_dir: &Path,
) -> Result<(u64, u64, bool), rusqlite::Error> {
    let mut stmt =
        native.prepare("SELECT blob_sha256, domain FROM artifacts WHERE blob_sha256 != ''")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut verified = 0;
    let mut missing = 0;
    for row in rows {
        let (hash, domain) = row?;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok((verified, missing, false));
        }
        let namespace = if domain == "study:personal" {
            "personal"
        } else {
            "work"
        };
        let path = vault_dir.join(namespace).join(&hash[..2]).join(&hash);
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing += 1;
                continue;
            }
            Err(_) => return Ok((verified, missing, false)),
        };
        if verify_blob_bytes(&bytes, &hash).is_err() {
            return Ok((verified, missing, false));
        }
        verified += 1;
    }
    Ok((verified, missing, true))
}

fn work_only_has_no_private_hits(native: &ReadPool) -> Result<bool, ParityError> {
    let conn = native.connection()?;
    let private_ids = conn
        .prepare("SELECT id FROM artifacts WHERE sensitivity='private_self'")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let private = private_ids
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    let browsed = browse(native, AccessScope::WorkOnly, None, None, None, None, 100)
        .map_err(|error| ParityError::Search(error.to_string()))?;
    if browsed.iter().any(|item| private.contains(&item.id)) {
        return Ok(false);
    }
    let mut terms = Vec::new();
    let mut chunks = conn.prepare(
        "SELECT heading,raw_text FROM chunks WHERE artifact_id IN (SELECT id FROM artifacts WHERE sensitivity='private_self')",
    )?;
    for row in chunks.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (heading, body) = row?;
        terms.extend(crate::search::cjk_tokens(&format!("{heading} {body}")));
    }
    terms.sort();
    terms.dedup();
    for term in terms {
        let hits = search(native, AccessScope::WorkOnly, &term, None, 100, 0)
            .map_err(|error| ParityError::Search(error.to_string()))?;
        if hits
            .hits
            .iter()
            .any(|hit| private.contains(&hit.artifact_id))
        {
            return Ok(false);
        }
    }
    let entities = conn
        .prepare("SELECT id FROM entities")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for entity_id in entities {
        let bundle = evidence_bundle(native, AccessScope::WorkOnly, &entity_id, 100)
            .map_err(|error| ParityError::Search(error.to_string()))?;
        if bundle["docs"].as_array().is_some_and(|docs| {
            docs.iter().any(|doc| {
                doc["artifact_id"]
                    .as_str()
                    .is_some_and(|id| private.contains(id))
            })
        }) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Verify a deterministic sample of actual legacy FTS matches against the same artifact, not just any hit.
fn positive_probes(legacy: &Connection, native: &Connection) -> rusqlite::Result<(usize, usize)> {
    let art_f = crate::policy::ScopePolicy::default().sql_filter(
        crate::model::AccessScope::WorkOnly,
        crate::policy::ScopeTable::Artifacts,
        "a",
    );
    let mut sample = legacy.prepare(&format!(
        "SELECT c.cid,c.artifact_id,c.heading,c.raw_text FROM chunks c JOIN artifacts a ON c.artifact_id=a.id WHERE a.lifecycle_status='canonical' AND {} ORDER BY c.cid LIMIT 64",
        art_f.sql
    ))?;
    let mut rows = sample.query(rusqlite::params_from_iter(art_f.params))?;
    let mut old =
        legacy.prepare("SELECT 1 FROM chunks_fts WHERE rowid=? AND chunks_fts MATCH ?")?;
    let mut new=native.prepare("SELECT 1 FROM chunks_fts JOIN chunks c ON c.id=chunks_fts.rowid WHERE c.artifact_id=? AND chunks_fts MATCH ?")?;
    let mut probes = 0;
    let mut misses = 0;
    while let Some(row) = rows.next()? {
        let (id, artifact, heading, text): (i64, String, String, String) =
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        for term in crate::search::cjk_tokens(&format!("{heading} {text}"))
            .into_iter()
            .rev()
        {
            let expr = format!("\"{term}\"");
            if old.exists(rusqlite::params![id, expr])? {
                probes += 1;
                misses += usize::from(!new.exists(rusqlite::params![artifact, expr])?);
                break;
            }
        }
    }
    Ok((probes, misses))
}

fn compare_zero_hit_queries(
    legacy: &Connection,
    native: &Connection,
) -> Result<Vec<String>, rusqlite::Error> {
    let mut differences = Vec::new();
    for term in ["__parity_zero_hit_work__", "__parity_zero_hit_private__"] {
        let old = legacy.query_row(
            "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH ?",
            [format!("\"{term}\"")],
            |r| r.get::<_, i64>(0),
        )?;
        let new = native.query_row(
            "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH ?",
            [format!("\"{term}\"")],
            |r| r.get::<_, i64>(0),
        )?;
        if old != new {
            differences.push(term.to_owned());
        }
    }
    Ok(differences)
}
