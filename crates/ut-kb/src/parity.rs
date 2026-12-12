//! Structural parity checks between a legacy TS database and native storage.

use crate::store::{ReadPool, StoreError};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ParityError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("store: {0}")]
    Store(#[from] StoreError),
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
    pub private_self_work_only_zero: bool,
    pub zero_hit_differences: Vec<String>,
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
    let lifecycle_match = legacy
        .query_row(
            "SELECT count(*) FROM artifacts WHERE lifecycle_status='canonical'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(-1)
        == native_conn
            .query_row(
                "SELECT count(*) FROM artifacts WHERE lifecycle='canonical'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(-2);
    let private_self_work_only_zero = native_conn.query_row(
        "SELECT count(*) FROM artifacts WHERE domain LIKE 'work:%' AND sensitivity='private_self'",
        [],
        |r| r.get::<_, i64>(0),
    )? == 0;
    Ok(ParityReport {
        counts_match: old == new,
        legacy: old,
        native: new,
        lifecycle_match,
        vault_hashes_match: compare_vault_hashes(&legacy, &native_conn)?
            && vault_dir.is_none_or(|dir| verify_vault_files(&native_conn, dir)),
        private_self_work_only_zero,
        zero_hit_differences: compare_zero_hit_queries(&legacy, &native_conn)?,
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

fn verify_vault_files(native: &Connection, vault_dir: &Path) -> bool {
    let mut stmt =
        match native.prepare("SELECT blob_sha256, domain FROM artifacts WHERE blob_sha256 != ''") {
            Ok(stmt) => stmt,
            Err(_) => return false,
        };
    let rows = match stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
        Ok(rows) => rows,
        Err(_) => return false,
    };
    for row in rows.flatten() {
        let (hash, domain) = row;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let namespace = if domain == "study:personal" {
            "personal"
        } else {
            "work"
        };
        let path = vault_dir.join(namespace).join(&hash[..2]).join(&hash);
        let Ok(bytes) = std::fs::read(path) else {
            return false;
        };
        if hex::encode(Sha256::digest(bytes)) != hash.to_lowercase() {
            return false;
        }
    }
    true
}

fn compare_zero_hit_queries(
    legacy: &Connection,
    native: &Connection,
) -> Result<Vec<String>, rusqlite::Error> {
    let mut differences = Vec::new();
    for term in ["__parity_zero_hit_work__", "__parity_zero_hit_private__"] {
        let old = legacy
            .query_row(
                "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH ?",
                [term],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0);
        let new = native
            .query_row(
                "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH ?",
                [term],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0);
        if old != new {
            differences.push(term.to_owned());
        }
    }
    Ok(differences)
}
