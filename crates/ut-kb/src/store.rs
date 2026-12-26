//! SQLite storage with OS-level read-only connections and one serialized writer.

use crate::search::cjk_tokens;
use rusqlite::{Connection, OpenFlags, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use thiserror::Error;

/// Threshold distinguishing Unix milliseconds (~1.7e12) from Unix seconds (~1.7e9).
/// 100_000_000_000 seconds is year 5138; 100_000_000_000 ms is March 1973.
pub const EPOCH_MS_THRESHOLD: i64 = 100_000_000_000;

/// Marker `migration_epoch` recorded in `freshness` for one-shot legacy static archive mounts.
pub const LEGACY_STATIC_ARCHIVE_EPOCH: &str = "legacy-static-archive";

/// Marker `lifecycle_source` recorded on temporary worktree duplicate artifacts downgraded in v5.
pub const WORKTREE_CLEANUP_LIFECYCLE_SOURCE: &str = "migration_v5_worktree_cleanup";

/// Normalizes a Unix timestamp that may be expressed in milliseconds into Unix seconds.
pub const fn normalize_epoch_secs(ts: i64) -> i64 {
    if ts > EPOCH_MS_THRESHOLD {
        ts / 1000
    } else {
        ts
    }
}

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
             CREATE INDEX IF NOT EXISTS idx_entity_merges_canonical ON entity_merges(canonical_id);
             CREATE TABLE IF NOT EXISTS work_people_roster(
               person_key TEXT PRIMARY KEY,
               entity_id TEXT NOT NULL DEFAULT '',
               name TEXT NOT NULL,
               aliases_json TEXT NOT NULL DEFAULT '[]',
               org TEXT NOT NULL DEFAULT '',
               dept TEXT NOT NULL DEFAULT '',
               role_title TEXT NOT NULL DEFAULT '',
               employment_status TEXT NOT NULL DEFAULT 'active',
               leave_note TEXT NOT NULL DEFAULT '',
               tags_json TEXT NOT NULL DEFAULT '[]',
               in_pool INTEGER NOT NULL DEFAULT 0,
               source TEXT NOT NULL DEFAULT '',
               updated_at TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_work_roster_entity ON work_people_roster(entity_id);
             CREATE INDEX IF NOT EXISTS idx_work_roster_status ON work_people_roster(employment_status);
             CREATE TABLE IF NOT EXISTS work_staffing_runs(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               source TEXT NOT NULL DEFAULT 'staffing',
               snapshot_at TEXT NOT NULL DEFAULT '',
               week0 TEXT NOT NULL DEFAULT '',
               status TEXT NOT NULL CHECK (status IN ('ok', 'error')),
               error TEXT NOT NULL DEFAULT '',
               people_count INTEGER NOT NULL DEFAULT 0,
               booking_count INTEGER NOT NULL DEFAULT 0,
               project_count INTEGER NOT NULL DEFAULT 0,
               warnings_json TEXT NOT NULL DEFAULT '[]',
               raw_snapshot_sha256 TEXT NOT NULL DEFAULT '',
               created_at TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_work_staffing_runs_status ON work_staffing_runs(status, id DESC);
             CREATE TABLE IF NOT EXISTS work_staffing_bookings(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               run_id INTEGER NOT NULL,
               person_key TEXT NOT NULL,
               person_name TEXT NOT NULL,
               project_name TEXT NOT NULL,
               project_code TEXT NOT NULL DEFAULT '',
               project_entity_id TEXT NOT NULL DEFAULT '',
               start_date TEXT NOT NULL,
               end_date TEXT NOT NULL,
               weeks INTEGER NOT NULL DEFAULT 1,
               pct INTEGER NOT NULL DEFAULT 0,
               status TEXT NOT NULL DEFAULT 'confirmed',
               booker TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_work_bookings_run_person ON work_staffing_bookings(run_id, person_key);
             CREATE INDEX IF NOT EXISTS idx_work_bookings_run_proj ON work_staffing_bookings(run_id, project_entity_id, project_name);
             CREATE TABLE IF NOT EXISTS work_staffing_projects(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               run_id INTEGER NOT NULL,
               project_name TEXT NOT NULL,
               project_code TEXT NOT NULL DEFAULT '',
               project_entity_id TEXT NOT NULL DEFAULT '',
               owner TEXT NOT NULL DEFAULT '',
               architect TEXT NOT NULL DEFAULT '',
               backup TEXT NOT NULL DEFAULT '',
               people_now INTEGER,
               effort_now REAL,
               pw_ahead REAL,
               pw_past REAL,
               posts_json TEXT NOT NULL DEFAULT '{}'
             );
             CREATE INDEX IF NOT EXISTS idx_work_sproj_run_entity ON work_staffing_projects(run_id, project_entity_id, project_name);",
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
        if !matches!(schema.as_str(), "1" | "2" | "3" | "4" | "5") {
            return Err(StoreError::Invalid(format!(
                "unsupported KB schema {schema}"
            )));
        }
        if schema == "1" {
            rebuild_fts(conn)?;
        }
        if schema != "5" {
            migrate_to_v5(conn)?;
            conn.execute(
                "INSERT OR REPLACE INTO meta(key,value) VALUES('schema_version','5')",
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

/// Idempotent Schema v5 migration:
/// 1. Normalizes millisecond `mtime` values (> 1e11) to Unix seconds in `artifacts` and
///    `artifact_versions`, keeping existing `'mtime:...'` version bindings intact.
/// 2. Seeds baseline `freshness` rows for historical `legacy_import` static archive mounts so they
///    do not permanently trigger false `Stale / sync_unknown` alerts.
/// 3. Marks obsolete temporary `repo:SStudioBot-*` worktree duplicates (excluding main
///    `repo:SStudioBot` and human-pinned canonical overrides) as `lifecycle = 'legacy'`.
/// 4. Backfills missing `entity_id` (`ent:proj:<slug>`) on `work:project:<slug>` artifacts, chunks,
///    and events.
fn migrate_to_v5(conn: &Connection) -> Result<(), StoreError> {
    // 1a. Keep currently-bound mtime-based versions aligned before dividing artifacts.mtime by 1000.
    let threshold = EPOCH_MS_THRESHOLD;
    conn.execute(
        "UPDATE claims
         SET source_version = (
             SELECT 'mtime:' || (a.mtime / 1000) || ':' || a.version_label
             FROM artifacts a WHERE a.id = claims.source_artifact
         )
         WHERE source_artifact IS NOT NULL
           AND EXISTS (
             SELECT 1 FROM artifacts a
             WHERE a.id = claims.source_artifact
               AND a.mtime > ?1
               AND COALESCE(NULLIF(a.content_sha256,''), NULLIF(a.blob_sha256,'')) IS NULL
               AND claims.source_version = 'mtime:' || a.mtime || ':' || a.version_label
           )",
        [threshold],
    )?;
    conn.execute(
        "UPDATE events
         SET source_version = (
             SELECT 'mtime:' || (a.mtime / 1000) || ':' || a.version_label
             FROM artifacts a WHERE a.id = events.artifact_id
         )
         WHERE artifact_id IS NOT NULL
           AND EXISTS (
             SELECT 1 FROM artifacts a
             WHERE a.id = events.artifact_id
               AND a.mtime > ?1
               AND COALESCE(NULLIF(a.content_sha256,''), NULLIF(a.blob_sha256,'')) IS NULL
               AND events.source_version = 'mtime:' || a.mtime || ':' || a.version_label
           )",
        [threshold],
    )?;
    conn.execute(
        "UPDATE relations
         SET evidence_version = (
             SELECT 'mtime:' || (a.mtime / 1000) || ':' || a.version_label
             FROM artifacts a WHERE a.id = relations.evidence_artifact
         )
         WHERE evidence_artifact IS NOT NULL
           AND EXISTS (
             SELECT 1 FROM artifacts a
             WHERE a.id = relations.evidence_artifact
               AND a.mtime > ?1
               AND COALESCE(NULLIF(a.content_sha256,''), NULLIF(a.blob_sha256,'')) IS NULL
               AND relations.evidence_version = 'mtime:' || a.mtime || ':' || a.version_label
           )",
        [threshold],
    )?;

    // 1b. Normalize millisecond mtimes to Unix seconds.
    conn.execute(
        "UPDATE artifacts SET mtime = mtime / 1000 WHERE mtime > ?1",
        [threshold],
    )?;
    conn.execute(
        "UPDATE artifact_versions SET mtime = mtime / 1000 WHERE mtime > ?1",
        [threshold],
    )?;

    // 2. Seed baseline freshness rows for legacy static archive mounts (never overwrites active rows).
    seed_legacy_archive_freshness(conn)?;

    // 3. Downgrade duplicate temporary SStudioBot worktree clones to legacy, preserving main repo
    //    and any explicit human canonical pin.
    conn.execute(
        "UPDATE artifacts
         SET lifecycle = 'legacy',
             lifecycle_source = ?1,
             superseded_by = NULL
         WHERE mount_id LIKE 'repo:SStudioBot-%'
           AND mount_id != 'repo:SStudioBot'
           AND lifecycle != 'legacy'
           AND NOT EXISTS (
             SELECT 1 FROM human_overrides h
             WHERE h.target_key IN ('doc:' || artifacts.id, 'artifact:' || artifacts.id, artifacts.id)
               AND (h.pin_canonical = 1 OR h.override_lifecycle = 'canonical')
           )",
        [WORKTREE_CLEANUP_LIFECYCLE_SOURCE],
    )?;

    // 4. Backfill missing entity_id on work:project:<slug> records.
    conn.execute(
        "UPDATE artifacts
         SET entity_id = 'ent:proj:' || substr(domain, 14)
         WHERE domain LIKE 'work:project:%'
           AND length(domain) > 13
           AND (entity_id IS NULL OR entity_id = '')",
        [],
    )?;
    conn.execute(
        "UPDATE chunks
         SET entity_id = 'ent:proj:' || substr(domain, 14)
         WHERE domain LIKE 'work:project:%'
           AND length(domain) > 13
           AND (entity_id IS NULL OR entity_id = '')",
        [],
    )?;
    conn.execute(
        "UPDATE events
         SET entity_id = 'ent:proj:' || substr(domain, 14)
         WHERE domain LIKE 'work:project:%'
           AND length(domain) > 13
           AND (entity_id IS NULL OR entity_id = '')",
        [],
    )?;
    Ok(())
}

/// Inserts baseline `freshness` rows for one-shot legacy static archive mounts that do not yet
/// have an entry in `freshness`. Existing rows (such as active live sources) are untouched.
pub fn seed_legacy_archive_freshness(conn: &Connection) -> Result<(), StoreError> {
    conn.execute(
        "INSERT OR IGNORE INTO freshness(
             id,
             last_source_seen_at,
             last_ingested_at,
             last_successful_sync_at,
             last_indexed_at,
             stale_reason,
             migration_epoch
         )
         SELECT
             mount_id,
             CAST(CASE WHEN MAX(mtime) > 0 THEN MAX(mtime) ELSE unixepoch() END AS TEXT),
             CAST(CASE WHEN MAX(mtime) > 0 THEN MAX(mtime) ELSE unixepoch() END AS TEXT),
             CAST(CASE WHEN MAX(mtime) > 0 THEN MAX(mtime) ELSE unixepoch() END AS TEXT),
             CAST(CASE WHEN MAX(mtime) > 0 THEN MAX(mtime) ELSE unixepoch() END AS TEXT),
             NULL,
             ?1
         FROM artifacts
         WHERE mount_id != ''
           AND lifecycle_source IN ('legacy_import', ?2)
         GROUP BY mount_id",
        params![
            LEGACY_STATIC_ARCHIVE_EPOCH,
            WORKTREE_CLEANUP_LIFECYCLE_SOURCE
        ],
    )?;
    Ok(())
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

    #[test]
    fn schema_v5_migration_normalizes_mtimes_seeds_freshness_and_downgrades_worktrees() {
        let d = tempfile::TempDir::new().unwrap();
        let p = d.path().join("kb.sqlite");
        let store = Store::create(&p).unwrap();

        // Simulate a v4 database with mixed ms/s mtimes, mtime-bound relation versions,
        // missing freshness on legacy mounts, duplicate SStudioBot-* worktree mounts, and
        // work:project:* artifacts missing entity_id.
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,version_label,lifecycle,lifecycle_source) VALUES
                       ('art:legacy:ms','markdown','repo_doc','work:demo',NULL,'westwell-projects','file:///old.md','Old Doc','old',1796800000123,'public_work','doc','v1','canonical','legacy_import'),
                       ('art:live:sec','feishu_mail','external_source','work:demo',NULL,'source:feishu_mail','source://m1','New Mail','new',1797822700,'public_work','mail','','canonical','source_sync'),
                       ('art:main:repo','markdown','repo_doc','work:untread',NULL,'repo:SStudioBot','file:///main.md','Main Repo','main',1796800000456,'public_work','doc','','canonical','legacy_import'),
                       ('art:wt:dup','markdown','repo_doc','work:untread',NULL,'repo:SStudioBot-d363','file:///dup.md','Worktree Dup','dup',1796800000789,'public_work','doc','','canonical','legacy_import'),
                       ('art:wt:pinned','markdown','repo_doc','work:untread',NULL,'repo:SStudioBot-f4','file:///pin.md','Pinned Dup','pin',1796800000999,'public_work','doc','','canonical','legacy_import'),
                       ('art:proj:noent','project_event','structured','work:project:untread',NULL,'hub:project_events','record://hub/1','Event','ev',1797822300,'standard','structured','','canonical','ingest');
                     INSERT INTO artifact_versions(artifact_id,version_no,blob_key,blob_sha256,mtime,title,pinned,created_at) VALUES
                       ('art:legacy:ms',1,'k1','sha1',1796800000123,'Old Doc',0,'2026-12-09');
                     INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                       ('art:proj:noent','work:project:untread',NULL,0,'Event','body',5);
                     INSERT INTO events(event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity,source_version) VALUES
                       ('ev:ms','note','work:demo',NULL,'2026-12-09','agent','s','art:legacy:ms','public_work','mtime:1796800000123:v1'),
                       ('ev:proj','decision','work:project:untread',NULL,'2026-12-21','hub','s','art:proj:noent','standard','sha');
                     INSERT INTO relations(src,dst,rel,weight,confidence,evidence_artifact,evidence_version) VALUES
                       ('ent:a','ent:b','relates_to',1.0,'observed','art:legacy:ms','mtime:1796800000123:v1');
                     INSERT INTO human_overrides(target_key,target_kind,verdict,pin_canonical,updated_at) VALUES
                       ('doc:art:wt:pinned','artifact','keep',1,'2026-12-20');
                     INSERT INTO freshness(id,last_source_seen_at,last_ingested_at,last_successful_sync_at,last_indexed_at,stale_reason,migration_epoch) VALUES
                       ('source:feishu_mail','1797822700','1797822700','1797822700','1797822700',NULL,'rust-v030');
                     UPDATE meta SET value='4' WHERE key='schema_version';",
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);

        // Opening upgrades v4 -> v5.
        let store = Store::open(&p).unwrap();
        let conn = store.read_pool().unwrap().connection().unwrap();

        let schema: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(schema, "5");

        // 1. All mtimes normalized to seconds, newest is now art:live:sec.
        let ms_left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM artifacts WHERE mtime > ?1",
                [EPOCH_MS_THRESHOLD],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ms_left, 0);
        let av_ms_left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM artifact_versions WHERE mtime > ?1",
                [EPOCH_MS_THRESHOLD],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(av_ms_left, 0);
        let top_id: String = conn
            .query_row(
                "SELECT id FROM artifacts ORDER BY mtime DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(top_id, "art:live:sec");

        // mtime-based versions stayed bound after ms->s normalization.
        let ev_ver: String = conn
            .query_row(
                "SELECT source_version FROM events WHERE event_key='ev:ms'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ev_ver, "mtime:1796800000:v1");
        let rel_ver: String = conn
            .query_row(
                "SELECT evidence_version FROM relations WHERE src='ent:a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rel_ver, "mtime:1796800000:v1");

        // 2. Legacy mounts received baseline freshness without touching active source:feishu_mail.
        let (leg_indexed, leg_epoch): (String, String) = conn
            .query_row(
                "SELECT last_indexed_at, migration_epoch FROM freshness WHERE id='westwell-projects'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(leg_indexed, "1796800000");
        assert_eq!(leg_epoch, LEGACY_STATIC_ARCHIVE_EPOCH);
        let mail_epoch: String = conn
            .query_row(
                "SELECT migration_epoch FROM freshness WHERE id='source:feishu_mail'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mail_epoch, "rust-v030");

        // 3. Duplicate worktree downgraded to legacy; main repo and human-pinned row preserved.
        let life = |id: &str| -> String {
            conn.query_row("SELECT lifecycle FROM artifacts WHERE id=?", [id], |r| {
                r.get(0)
            })
            .unwrap()
        };
        assert_eq!(life("art:main:repo"), "canonical");
        assert_eq!(life("art:wt:dup"), "legacy");
        assert_eq!(life("art:wt:pinned"), "canonical");

        // 4. work:project:untread missing entity_id backfilled across artifacts, chunks, events.
        let art_ent: String = conn
            .query_row(
                "SELECT entity_id FROM artifacts WHERE id='art:proj:noent'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let chunk_ent: String = conn
            .query_row(
                "SELECT entity_id FROM chunks WHERE artifact_id='art:proj:noent'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let ev_ent: String = conn
            .query_row(
                "SELECT entity_id FROM events WHERE event_key='ev:proj'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(art_ent, "ent:proj:untread");
        assert_eq!(chunk_ent, "ent:proj:untread");
        assert_eq!(ev_ent, "ent:proj:untread");

        // Idempotent if re-triggered.
        drop(conn);
        store
            .transaction(|tx| {
                tx.execute("UPDATE meta SET value='4' WHERE key='schema_version'", [])?;
                Ok(())
            })
            .unwrap();
        drop(store);
        let store2 = Store::open(&p).unwrap();
        let conn2 = store2.read_pool().unwrap().connection().unwrap();
        let legacy_mtime: i64 = conn2
            .query_row(
                "SELECT mtime FROM artifacts WHERE id='art:legacy:ms'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(legacy_mtime, 1_796_800_000);
    }
}
