//! Append-only migration capture queue. It is intentionally separate from the legacy KB.

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaptureEntry {
    pub capture_id: String,
    pub source_identity: String,
    pub source_kind: String,
    pub source_node: String,
    pub observed_hash: String,
    pub observed_at: i64,
    pub blob_ref: Option<String>,
    pub parser_version: String,
    pub migration_epoch: String,
    pub payload_json: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaptureStats {
    pub pending: u64,
    pub total: u64,
}

#[derive(Debug)]
pub struct CaptureQueue {
    path: PathBuf,
}

impl CaptureQueue {
    pub fn open(path: impl Into<PathBuf>) -> rusqlite::Result<Self> {
        let path = path.into();
        let conn = Connection::open(&path)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; CREATE TABLE IF NOT EXISTS captures (seq INTEGER PRIMARY KEY AUTOINCREMENT, capture_id TEXT NOT NULL UNIQUE, source_identity TEXT NOT NULL, source_kind TEXT NOT NULL, source_node TEXT NOT NULL, observed_hash TEXT NOT NULL, observed_at INTEGER NOT NULL, blob_ref TEXT, parser_version TEXT NOT NULL, migration_epoch TEXT NOT NULL, payload_json TEXT NOT NULL, imported_at INTEGER); CREATE INDEX IF NOT EXISTS captures_pending ON captures(imported_at, seq);")?;
        Ok(Self { path })
    }

    pub fn from_home(home: &Path) -> rusqlite::Result<Self> {
        Self::open(home.join("migration-capture.sqlite"))
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    fn conn(&self) -> rusqlite::Result<Connection> {
        Connection::open(&self.path)
    }

    /// Appending is idempotent by the caller's stable capture identity. Errors are returned so the
    /// caller can log them, while the hub's hooks deliberately ignore this result.
    pub fn append(&self, entry: &CaptureEntry) -> rusqlite::Result<bool> {
        let conn = self.conn()?;
        let n=conn.execute("INSERT OR IGNORE INTO captures(capture_id,source_identity,source_kind,source_node,observed_hash,observed_at,blob_ref,parser_version,migration_epoch,payload_json) VALUES(?,?,?,?,?,?,?,?,?,?)",params![entry.capture_id,entry.source_identity,entry.source_kind,entry.source_node,entry.observed_hash,entry.observed_at,entry.blob_ref,entry.parser_version,entry.migration_epoch,entry.payload_json])?;
        Ok(n == 1)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_payload(
        &self,
        capture_id: &str,
        source_identity: &str,
        source_kind: &str,
        source_node: &str,
        observed_at: i64,
        parser_version: &str,
        migration_epoch: &str,
        payload_json: &str,
    ) -> rusqlite::Result<bool> {
        let hash = hex::encode(Sha256::digest(payload_json.as_bytes()));
        self.append(&CaptureEntry {
            capture_id: capture_id.into(),
            source_identity: source_identity.into(),
            source_kind: source_kind.into(),
            source_node: source_node.into(),
            observed_hash: hash,
            observed_at,
            blob_ref: None,
            parser_version: parser_version.into(),
            migration_epoch: migration_epoch.into(),
            payload_json: payload_json.into(),
        })
    }

    pub fn stats(&self) -> rusqlite::Result<CaptureStats> {
        let c = self.conn()?;
        Ok(CaptureStats {
            pending: c.query_row(
                "SELECT count(*) FROM captures WHERE imported_at IS NULL",
                [],
                |r| r.get::<_, i64>(0),
            )? as u64,
            total: c.query_row("SELECT count(*) FROM captures", [], |r| r.get::<_, i64>(0))? as u64,
        })
    }
    pub fn pending(&self, limit: u32) -> rusqlite::Result<Vec<CaptureEntry>> {
        let c = self.conn()?;
        let mut st=c.prepare("SELECT capture_id,source_identity,source_kind,source_node,observed_hash,observed_at,blob_ref,parser_version,migration_epoch,payload_json FROM captures WHERE imported_at IS NULL ORDER BY seq LIMIT ?")?;
        st.query_map([limit.clamp(1, 1000)], |r| {
            Ok(CaptureEntry {
                capture_id: r.get(0)?,
                source_identity: r.get(1)?,
                source_kind: r.get(2)?,
                source_node: r.get(3)?,
                observed_hash: r.get(4)?,
                observed_at: r.get(5)?,
                blob_ref: r.get(6)?,
                parser_version: r.get(7)?,
                migration_epoch: r.get(8)?,
                payload_json: r.get(9)?,
            })
        })
        .and_then(|it| it.collect())
    }
    pub fn mark_imported(&self, capture_id: &str, imported_at: i64) -> rusqlite::Result<bool> {
        let c = self.conn()?;
        Ok(c.execute(
            "UPDATE captures SET imported_at=? WHERE capture_id=? AND imported_at IS NULL",
            params![imported_at, capture_id],
        )? == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn append_is_idempotent_and_stats_are_durable() {
        let d = tempfile::TempDir::new().unwrap();
        let q = CaptureQueue::open(d.path().join("migration-capture.sqlite")).unwrap();
        let e = CaptureEntry {
            capture_id: "c1".into(),
            source_identity: "file:a".into(),
            source_kind: "file".into(),
            source_node: "mac".into(),
            observed_hash: "h".into(),
            observed_at: 1,
            blob_ref: None,
            parser_version: "p1".into(),
            migration_epoch: "e1".into(),
            payload_json: "{}".into(),
        };
        assert!(q.append(&e).unwrap());
        assert!(!q.append(&e).unwrap());
        assert_eq!(
            q.stats().unwrap(),
            CaptureStats {
                pending: 1,
                total: 1
            }
        );
        assert!(q.mark_imported("c1", 2).unwrap());
        assert_eq!(q.stats().unwrap().pending, 0);
    }
    #[test]
    fn failed_path_does_not_touch_main_flow() {
        let d = tempfile::TempDir::new().unwrap();
        let q = CaptureQueue::open(d.path().join("q.sqlite")).unwrap();
        let missing = CaptureQueue::open(d.path().join("missing").join("q.sqlite"));
        assert!(missing.is_err());
        assert_eq!(q.stats().unwrap().total, 0);
    }
}
