//! SQLite storage with OS-level read-only connections and one serialized writer.

use crate::search::cjk_tokens;
use rusqlite::{Connection, OpenFlags, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database path does not exist: {0}")]
    Missing(PathBuf),
    #[error("invalid database operation: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct StoreOptions {
    pub busy_timeout_ms: u64,
}
impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            busy_timeout_ms: 15_000,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReadPool {
    path: PathBuf,
    opts: StoreOptions,
}
impl ReadPool {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        if !path.exists() {
            return Err(StoreError::Missing(path));
        }
        Ok(Self {
            path,
            opts: StoreOptions::default(),
        })
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn connection(&self) -> Result<Connection, StoreError> {
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_millis(self.opts.busy_timeout_ms))?;
        conn.execute_batch("PRAGMA query_only = ON;")?;
        Ok(conn)
    }
    pub fn with_connection<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let conn = self.connection()?;
        f(&conn)
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    path: PathBuf,
    writer: Arc<Mutex<Connection>>,
}
impl Store {
    pub fn create(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| StoreError::Invalid(e.to_string()))?;
        }
        let conn = Connection::open(&path)?;
        conn.busy_timeout(std::time::Duration::from_millis(15_000))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 15000;",
        )?;
        init_schema(&conn)?;
        Ok(Self {
            path,
            writer: Arc::new(Mutex::new(conn)),
        })
    }
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        if !path.exists() {
            return Err(StoreError::Missing(path));
        }
        Self::create(path)
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn read_pool(&self) -> Result<ReadPool, StoreError> {
        ReadPool::open(self.path.clone())
    }
    pub fn transaction<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut conn = self
            .writer
            .lock()
            .map_err(|_| StoreError::Invalid("writer mutex poisoned".into()))?;
        let tx = conn.transaction()?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }
}

pub fn init_schema(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("PRAGMA foreign_keys = ON; BEGIN IMMEDIATE;")?;
    let result = (|| {
        conn.execute_batch("CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS entities(id TEXT PRIMARY KEY, kind TEXT NOT NULL, domain TEXT NOT NULL, name TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '', aliases_json TEXT NOT NULL DEFAULT '[]', updated_at TEXT NOT NULL DEFAULT '');
        CREATE TABLE IF NOT EXISTS artifacts(id TEXT PRIMARY KEY, kind TEXT NOT NULL, category TEXT NOT NULL DEFAULT 'repo_doc', domain TEXT NOT NULL, entity_id TEXT, mount_id TEXT NOT NULL DEFAULT '', uri TEXT NOT NULL, title TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '', mtime INTEGER NOT NULL DEFAULT 0, source_size INTEGER NOT NULL DEFAULT 0, content_sha256 TEXT NOT NULL DEFAULT '', sensitivity TEXT NOT NULL DEFAULT 'standard', doc_class TEXT NOT NULL DEFAULT 'research_ref', doc_class_confidence REAL NOT NULL DEFAULT 1.0, entity_confidence REAL NOT NULL DEFAULT 1.0, classification_source TEXT NOT NULL DEFAULT 'l2_rule', doc_family_id TEXT NOT NULL DEFAULT '', version_rank TEXT NOT NULL DEFAULT '{}', version_label TEXT NOT NULL DEFAULT '', lifecycle TEXT NOT NULL DEFAULT 'canonical', lifecycle_source TEXT NOT NULL DEFAULT 'auto', superseded_by TEXT, blob_key TEXT NOT NULL DEFAULT '', blob_sha256 TEXT NOT NULL DEFAULT '', vault_status TEXT NOT NULL DEFAULT 'none');
        CREATE INDEX IF NOT EXISTS idx_artifacts_domain ON artifacts(domain); CREATE INDEX IF NOT EXISTS idx_artifacts_family ON artifacts(doc_family_id);
        CREATE TABLE IF NOT EXISTS artifact_versions(id INTEGER PRIMARY KEY, artifact_id TEXT NOT NULL, version_no INTEGER NOT NULL, blob_key TEXT NOT NULL, blob_sha256 TEXT NOT NULL, mtime INTEGER NOT NULL DEFAULT 0, title TEXT NOT NULL DEFAULT '', pinned INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL DEFAULT '', UNIQUE(artifact_id, blob_sha256));
        CREATE TABLE IF NOT EXISTS chunks(id INTEGER PRIMARY KEY, artifact_id TEXT NOT NULL, domain TEXT NOT NULL, entity_id TEXT, ordinal INTEGER NOT NULL DEFAULT 0, heading TEXT NOT NULL DEFAULT '', raw_text TEXT NOT NULL, est_tokens INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX IF NOT EXISTS idx_chunks_artifact ON chunks(artifact_id);
        CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(heading_tok, body_tok, content='');
        CREATE TABLE IF NOT EXISTS events(id INTEGER PRIMARY KEY, event_key TEXT UNIQUE, kind TEXT NOT NULL, domain TEXT NOT NULL, entity_id TEXT, ts TEXT NOT NULL, agent TEXT NOT NULL DEFAULT '', summary TEXT NOT NULL, artifact_id TEXT, sensitivity TEXT NOT NULL DEFAULT 'standard');
        CREATE TABLE IF NOT EXISTS claims(id INTEGER PRIMARY KEY, claim_key TEXT UNIQUE, domain TEXT NOT NULL, entity_id TEXT, topic TEXT NOT NULL, text TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active', superseded_by TEXT, source_artifact TEXT, doc_date TEXT NOT NULL DEFAULT '', confidence REAL NOT NULL DEFAULT 0.8, sensitivity TEXT NOT NULL DEFAULT 'standard');
        CREATE TABLE IF NOT EXISTS views(id INTEGER PRIMARY KEY, view_key TEXT UNIQUE, domain TEXT NOT NULL, entity_id TEXT, observer TEXT NOT NULL, topic TEXT NOT NULL, text TEXT NOT NULL, source_artifact TEXT, sensitivity TEXT NOT NULL DEFAULT 'standard');
        CREATE TABLE IF NOT EXISTS relations(src TEXT NOT NULL, dst TEXT NOT NULL, rel TEXT NOT NULL, weight REAL NOT NULL DEFAULT 1.0, confidence TEXT NOT NULL DEFAULT 'observed', evidence_artifact TEXT, evidence_version TEXT, evidence_quote TEXT NOT NULL DEFAULT '', meta_json TEXT NOT NULL DEFAULT '{}', first_seen TEXT NOT NULL DEFAULT '', last_seen TEXT NOT NULL DEFAULT '', PRIMARY KEY(src,dst,rel));
        CREATE INDEX IF NOT EXISTS idx_relations_dst ON relations(dst, rel);
        CREATE INDEX IF NOT EXISTS idx_relations_rel ON relations(rel);
        CREATE TABLE IF NOT EXISTS human_overrides(target_key TEXT PRIMARY KEY, target_kind TEXT NOT NULL, verdict TEXT NOT NULL, override_lifecycle TEXT, pin_canonical INTEGER NOT NULL DEFAULT 0, note TEXT NOT NULL DEFAULT '', updated_at TEXT NOT NULL DEFAULT '');
        CREATE TABLE IF NOT EXISTS freshness(id TEXT PRIMARY KEY, last_source_seen_at TEXT, last_ingested_at TEXT, last_successful_sync_at TEXT, last_indexed_at TEXT, stale_reason TEXT, migration_epoch TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS source_cursors(source_ref TEXT PRIMARY KEY, cursor TEXT NOT NULL, observed_at TEXT NOT NULL DEFAULT '');
        CREATE INDEX IF NOT EXISTS idx_artifacts_mount ON artifacts(mount_id);
        " )?;
        for (column, definition) in [
            ("source_size", "INTEGER NOT NULL DEFAULT 0"),
            ("content_sha256", "TEXT NOT NULL DEFAULT ''"),
        ] {
            let present: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('artifacts') WHERE name=?)",
                [column],
                |row| row.get(0),
            )?;
            if !present {
                conn.execute(
                    &format!("ALTER TABLE artifacts ADD COLUMN {column} {definition}"),
                    [],
                )?;
            }
        }
        for (table, source) in [("claims", "source_artifact"), ("events", "artifact_id")] {
            let bound: bool = conn.query_row(&format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name='source_version')"),[],|r|r.get(0))?;
            let version = "COALESCE(NULLIF(content_sha256,''),NULLIF(blob_sha256,''),'mtime:'||mtime||':'||version_label)";
            if !bound {
                conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN source_version TEXT;
                    UPDATE {table} SET source_version=(SELECT {version} FROM artifacts WHERE id={table}.{source}) WHERE {source} IS NOT NULL;"))?;
            }
            // Bind once, including for SQL writers. Editing the document must never rebind old claims.
            conn.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS bind_{table}_version AFTER INSERT ON {table}
                WHEN NEW.{source} IS NOT NULL AND NEW.source_version IS NULL BEGIN
                    UPDATE {table} SET source_version=(SELECT {version} FROM artifacts WHERE id=NEW.{source}) WHERE id=NEW.id;
                END;"))?;
        }
        for (column, definition) in [
            ("confidence", "TEXT NOT NULL DEFAULT 'observed'"),
            ("evidence_artifact", "TEXT"),
            ("evidence_version", "TEXT"),
            ("evidence_quote", "TEXT NOT NULL DEFAULT ''"),
            ("meta_json", "TEXT NOT NULL DEFAULT '{}'"),
            ("first_seen", "TEXT NOT NULL DEFAULT ''"),
            ("last_seen", "TEXT NOT NULL DEFAULT ''"),
        ] {
            let present: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('relations') WHERE name=?)",
                [column],
                |row| row.get(0),
            )?;
            if !present {
                conn.execute(
                    &format!("ALTER TABLE relations ADD COLUMN {column} {definition}"),
                    [],
                )?;
            }
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_relations_dst ON relations(dst, rel);
             CREATE INDEX IF NOT EXISTS idx_relations_rel ON relations(rel);
             CREATE INDEX IF NOT EXISTS idx_relations_evidence ON relations(evidence_artifact);
             CREATE TABLE IF NOT EXISTS ontology_l3_runs(
               pack_key TEXT PRIMARY KEY,
               content_fp TEXT NOT NULL,
               prompt_version TEXT NOT NULL,
               model TEXT NOT NULL DEFAULT '',
               artifact_count INTEGER NOT NULL DEFAULT 0,
               entities_written INTEGER NOT NULL DEFAULT 0,
               relations_written INTEGER NOT NULL DEFAULT 0,
               merges_applied INTEGER NOT NULL DEFAULT 0,
               rejected_ungrounded INTEGER NOT NULL DEFAULT 0,
               updated_at TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE IF NOT EXISTS entity_merges(
               alias_id TEXT PRIMARY KEY,
               canonical_id TEXT NOT NULL,
               reason TEXT NOT NULL DEFAULT '',
               confidence TEXT NOT NULL DEFAULT 'inferred',
               evidence_artifact TEXT,
               updated_at TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_entity_merges_canonical ON entity_merges(canonical_id);",
        )?;
        let rel_version = "COALESCE(NULLIF(content_sha256,''),NULLIF(blob_sha256,''),'mtime:'||mtime||':'||version_label)";
        conn.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS bind_relations_version AFTER INSERT ON relations
             WHEN NEW.evidence_artifact IS NOT NULL AND NEW.evidence_version IS NULL BEGIN
                 UPDATE relations SET evidence_version=(SELECT {rel_version} FROM artifacts WHERE id=NEW.evidence_artifact)
                 WHERE src=NEW.src AND dst=NEW.dst AND rel=NEW.rel;
             END;"
        ))?;
        // Contentless FTS deletes must use exactly the tokens inserted by this tokenizer version.
        let schema: String = conn.query_row(
            "SELECT COALESCE((SELECT value FROM meta WHERE key='schema_version'),'1')",
            [],
            |r| r.get(0),
        )?;
        if !matches!(schema.as_str(), "1" | "2" | "3" | "4") {
            return Err(StoreError::Invalid(format!(
                "unsupported KB schema {schema}"
            )));
        }
        if schema == "1" {
            rebuild_fts(conn)?;
        }
        if schema != "4" {
            conn.execute(
                "INSERT OR REPLACE INTO meta(key,value) VALUES('schema_version','4')",
                [],
            )?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            conn.execute_batch("COMMIT;")?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(e)
        }
    }
}

pub fn rebuild_fts(conn: &Connection) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO chunks_fts(chunks_fts) VALUES('delete-all')",
        [],
    )?;
    let mut stmt = conn.prepare("SELECT id, heading, raw_text FROM chunks ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, heading, text) = row?;
        let heading_tokens = cjk_tokens(&heading).join(" ");
        let body_tokens = cjk_tokens(&text).join(" ");
        conn.execute(
            "INSERT INTO chunks_fts(rowid,heading_tok,body_tok) VALUES(?,?,?)",
            params![id, heading_tokens, body_tokens],
        )?;
    }
    Ok(())
}

/// Adds one chunk to `chunks_fts` (rowid = `chunks.id`) without rebuilding the whole index.
pub fn index_chunk_fts(
    conn: &Connection,
    id: i64,
    heading: &str,
    text: &str,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO chunks_fts(rowid,heading_tok,body_tok) VALUES(?,?,?)",
        params![
            id,
            cjk_tokens(heading).join(" "),
            cjk_tokens(text).join(" ")
        ],
    )?;
    Ok(())
}

/// Removes one chunk from the contentless `chunks_fts`. FTS5 needs the exact tokens it indexed, so this
/// re-tokenizes the stored `heading`/`raw_text` the same way [`index_chunk_fts`] and [`rebuild_fts`] do.
pub fn unindex_chunk_fts(
    conn: &Connection,
    id: i64,
    heading: &str,
    text: &str,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO chunks_fts(chunks_fts,rowid,heading_tok,body_tok) VALUES('delete',?,?,?)",
        params![
            id,
            cjk_tokens(heading).join(" "),
            cjk_tokens(text).join(" ")
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn readonly_pool_cannot_write() {
        let d = tempfile::TempDir::new().unwrap();
        let p = d.path().join("kb.sqlite");
        let store = Store::create(&p).unwrap();
        let pool = store.read_pool().unwrap();
        let conn = pool.connection().unwrap();
        assert_eq!(
            conn.query_row("PRAGMA query_only", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(
            conn.execute("INSERT INTO meta VALUES('x','y')", [])
                .is_err()
        );
    }
    #[test]
    fn incremental_fts_matches_rebuild() {
        let d = tempfile::TempDir::new().unwrap();
        let store = Store::create(d.path().join("kb.sqlite")).unwrap();
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,raw_text) VALUES(7,'a','work:x','harbor roster 排班')",
                    [],
                )?;
                index_chunk_fts(tx, 7, "", "harbor roster 排班")?;
                Ok(())
            })
            .unwrap();
        let hits = |q: &str| -> i64 {
            let conn = store.read_pool().unwrap().connection().unwrap();
            conn.query_row(
                "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH ?",
                [q],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(hits("\"roster\""), 1);
        assert_eq!(hits("\"排班\""), 1);
        store
            .transaction(|tx| {
                unindex_chunk_fts(tx, 7, "", "harbor roster 排班")?;
                tx.execute("DELETE FROM chunks WHERE id=7", [])?;
                Ok(())
            })
            .unwrap();
        assert_eq!(hits("\"roster\""), 0);
    }
}
