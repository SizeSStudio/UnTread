//! Native-first KB routing with an explicit legacy fallback.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use super::{BridgeFreshness, KbCounts, KbScope, LegacyKbBridge, Provenance};
use ut_kb::model::{AccessScope, Lifecycle};
use ut_kb::search;
use ut_kb::store::ReadPool;

#[derive(Debug, Clone)]
pub struct NativeKbBridge {
    path: PathBuf,
    vault_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    migration_epoch: String,
    capture_queue_pending: u64,
}

#[derive(Debug, Clone)]
pub struct KbRouter {
    native: Option<Arc<NativeKbBridge>>,
    legacy: Option<Arc<LegacyKbBridge>>,
    home: Option<PathBuf>,
}

impl NativeKbBridge {
    pub fn from_env_or(home: &Path, capture_queue_pending: u64) -> Self {
        Self {
            path: std::env::var_os("UT_KB_DB")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("ut-kb.sqlite")),
            vault_dir: std::env::var_os("UT_KB_VAULT").map(PathBuf::from),
            home: Some(home.to_path_buf()),
            migration_epoch: "rust-v030".into(),
            capture_queue_pending,
        }
    }

    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            vault_dir: None,
            home: None,
            migration_epoch: "rust-v030".into(),
            capture_queue_pending: 0,
        }
    }

    pub fn with_vault_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.vault_dir = Some(path.into());
        self
    }

    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    pub fn with_capture_pending(mut self, pending: u64) -> Self {
        self.capture_queue_pending = pending;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn pool(&self) -> Result<ReadPool, String> {
        ReadPool::open(&self.path).map_err(|e| format!("native KB offline: {e}"))
    }

    fn last_updated(&self, conn: &Connection) -> Option<String> {
        let mut values = Vec::new();
        for (table, column) in [
            ("entities", "updated_at"),
            ("artifacts", "mtime"),
            ("events", "ts"),
            ("claims", "doc_date"),
        ] {
            let sql = format!(
                "SELECT {column} FROM {table} WHERE {column} IS NOT NULL AND {column} != '' ORDER BY {column} DESC LIMIT 1"
            );
            if let Ok(v) = conn.query_row(&sql, [], |r| r.get::<_, rusqlite::types::Value>(0)) {
                let value = match v {
                    rusqlite::types::Value::Integer(value) => value.to_string(),
                    rusqlite::types::Value::Real(value) => value.to_string(),
                    rusqlite::types::Value::Text(value) => value,
                    _ => String::new(),
                };
                if !value.is_empty() {
                    values.push(value);
                }
            }
        }
        values.into_iter().max()
    }

    fn counts(&self, conn: &Connection, scope: KbScope) -> KbCounts {
        let (artifact_filter, entity_filter, claim_filter) = match scope {
            KbScope::Owner => ("1=1", "1=1", "1=1"),
            KbScope::NonSensitive => (
                "a.sensitivity != 'private_self' AND a.domain != 'study:personal'",
                "e.domain != 'study:personal'",
                "c.sensitivity != 'private_self' AND c.domain != 'study:personal'",
            ),
            KbScope::WorkOnly => (
                "a.domain LIKE 'work:%' AND a.sensitivity != 'private_self'",
                "e.domain LIKE 'work:%'",
                "c.domain LIKE 'work:%' AND c.sensitivity != 'private_self'",
            ),
        };
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap_or(0) as u64;
        KbCounts {
            entities: count(&format!(
                "SELECT count(*) FROM entities e WHERE {entity_filter}"
            )),
            documents: count(&format!(
                "SELECT count(*) FROM artifacts a WHERE {artifact_filter} AND a.lifecycle='canonical'"
            )),
            chunks: count(&format!(
                "SELECT count(*) FROM chunks c JOIN artifacts a ON a.id=c.artifact_id WHERE {artifact_filter} AND a.lifecycle='canonical'"
            )),
            events: count(&format!(
                "SELECT count(*) FROM events e WHERE {entity_filter}"
            )),
            claims: count(&format!(
                "SELECT count(*) FROM claims c WHERE {claim_filter}"
            )),
        }
    }

    fn provenance(
        &self,
        scope: KbScope,
        freshness: BridgeFreshness,
        last: Option<String>,
    ) -> Provenance {
        let capture_queue_pending = self
            .home
            .as_deref()
            .map(super::sync::count_pending_capture)
            .unwrap_or(self.capture_queue_pending);
        Provenance {
            source: "ut_kb",
            freshness,
            last_updated_at: last,
            migration_epoch: self.migration_epoch.clone(),
            scope: scope.as_str().into(),
            capture_queue_pending,
        }
    }

    fn envelope(&self, scope: KbScope, data: Value, last: Option<String>) -> Value {
        json!({ "provenance": self.provenance(scope, BridgeFreshness::Live, last), "data": data })
    }

    fn with_query<T>(
        &self,
        f: impl FnOnce(&ReadPool, &Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        let pool = self.pool()?;
        let conn = pool.connection().map_err(|e| e.to_string())?;
        f(&pool, &conn)
    }

    pub fn status(&self, scope: KbScope) -> super::BridgeStatus {
        let result = self.pool().and_then(|pool| {
            let conn = pool.connection().map_err(|e| e.to_string())?;
            conn.query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |_| Ok(()),
            )
            .map_err(|e| format!("native KB offline: {e}"))?;
            let last = self.last_updated(&conn);
            Ok((conn, last))
        });
        match result {
            Ok((conn, last)) => super::BridgeStatus {
                available: true,
                path: self.path.display().to_string(),
                reason: None,
                provenance: self.provenance(scope, BridgeFreshness::Live, last),
                counts: self.counts(&conn, scope),
            },
            Err(reason) => super::BridgeStatus {
                available: false,
                path: self.path.display().to_string(),
                reason: Some(reason),
                provenance: self.provenance(scope, BridgeFreshness::Offline, None),
                counts: Default::default(),
            },
        }
    }

    pub fn call(&self, scope: KbScope, name: &str, args: &Value) -> Result<Value, String> {
        let native_scope = match scope {
            KbScope::Owner => AccessScope::Owner,
            KbScope::NonSensitive => AccessScope::NonSensitive,
            KbScope::WorkOnly => AccessScope::WorkOnly,
        };
        self.with_query(|pool, conn| {
            let last = self.last_updated(conn);
            let data = match name {
                "kb_overview" => serde_json::to_value(
                    search::overview(pool, native_scope).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_search" => serde_json::to_value(
                    search::search(
                        pool,
                        native_scope,
                        args.get("query")
                            .and_then(Value::as_str)
                            .ok_or("kb_search requires query")?,
                        args.get("domain").and_then(Value::as_str),
                        args.get("limit").and_then(Value::as_u64).unwrap_or(8) as u32,
                        args.get("token_budget")
                            .and_then(Value::as_i64)
                            .unwrap_or(4000),
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_browse" => serde_json::to_value(
                    search::browse(
                        pool,
                        native_scope,
                        args.get("entity_id").and_then(Value::as_str),
                        args.get("domain").and_then(Value::as_str),
                        args.get("kind").and_then(Value::as_str),
                        args.get("lifecycle")
                            .and_then(Value::as_str)
                            .map(Lifecycle::parse),
                        args.get("limit").and_then(Value::as_u64).unwrap_or(30) as u32,
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_outline" => serde_json::to_value(
                    search::outline(
                        pool,
                        native_scope,
                        args.get("artifact_id")
                            .and_then(Value::as_str)
                            .ok_or("kb_outline requires artifact_id")?,
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_read_chunk" => serde_json::to_value(
                    search::read_chunk(
                        pool,
                        native_scope,
                        args.get("artifact_id")
                            .and_then(Value::as_str)
                            .ok_or("kb_read_chunk requires artifact_id")?,
                        args.get("chunk_id").and_then(Value::as_i64),
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_claims" => serde_json::to_value(
                    search::claims(
                        pool,
                        native_scope,
                        args.get("entity_id").and_then(Value::as_str),
                        args.get("artifact_id").and_then(Value::as_str),
                        args.get("limit").and_then(Value::as_u64).unwrap_or(120) as u32,
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_evidence_bundle" => search::evidence_bundle(
                    pool,
                    native_scope,
                    args.get("entity_id")
                        .and_then(Value::as_str)
                        .ok_or("kb_evidence_bundle requires entity_id")?,
                    args.get("max_docs").and_then(Value::as_u64).unwrap_or(16) as u32,
                )
                .map_err(|e| e.to_string())?,
                _ => return Err(format!("unknown KB tool: {name}")),
            };
            Ok(self.envelope(scope, data, last))
        })
    }
}

impl KbRouter {
    pub fn new(native: Option<NativeKbBridge>, legacy: Option<LegacyKbBridge>) -> Self {
        Self {
            native: native.map(Arc::new),
            legacy: legacy.map(Arc::new),
            home: None,
        }
    }

    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    /// The native `ut-kb.sqlite`, when this hub has one configured.
    pub fn native_path(&self) -> Option<&Path> {
        self.native.as_ref().map(|n| n.path())
    }

    pub fn with_native(mut self, bridge: NativeKbBridge) -> Self {
        self.native = Some(Arc::new(bridge));
        self
    }

    pub fn with_native_vault_dir(mut self, path: impl Into<PathBuf>) -> Self {
        if let Some(native) = self.native.take() {
            self.native = Some(Arc::new((*native).clone().with_vault_dir(path)));
        }
        self
    }

    pub fn with_legacy(mut self, bridge: LegacyKbBridge) -> Self {
        self.legacy = Some(Arc::new(bridge));
        self
    }

    pub fn has_engine(&self) -> bool {
        self.native.is_some() || self.legacy.is_some()
    }

    pub fn status(&self, scope: KbScope) -> super::BridgeStatus {
        if let Some(native) = &self.native {
            let status = native.status(scope);
            if status.available {
                return status;
            }
        }
        if let Some(legacy) = &self.legacy {
            return legacy.status(scope);
        }
        super::BridgeStatus {
            available: false,
            path: String::new(),
            reason: Some("no KB engine configured".into()),
            provenance: Provenance {
                source: "offline",
                freshness: BridgeFreshness::Offline,
                last_updated_at: None,
                migration_epoch: "rust-v030".into(),
                scope: scope.as_str().into(),
                capture_queue_pending: self
                    .home
                    .as_deref()
                    .map(super::sync::count_pending_capture)
                    .unwrap_or(0),
            },
            counts: Default::default(),
        }
    }

    pub fn call(&self, scope: KbScope, name: &str, args: &Value) -> Result<Value, String> {
        if let Some(native) = &self.native {
            match native.call(scope, name, args) {
                Ok(value) => return Ok(value),
                Err(reason) if !reason.starts_with("native KB offline:") => return Err(reason),
                Err(_) => {}
            }
        }
        if let Some(legacy) = &self.legacy {
            let result = match name {
                "kb_overview" => legacy.overview(scope),
                "kb_browse" => legacy.browse(
                    scope,
                    args.get("entity_id").and_then(Value::as_str),
                    args.get("domain").and_then(Value::as_str),
                    args.get("kind").and_then(Value::as_str),
                    args.get("lifecycle").and_then(Value::as_str),
                    args.get("limit").and_then(Value::as_u64).unwrap_or(30) as u32,
                ),
                "kb_outline" => legacy.outline(
                    scope,
                    args.get("artifact_id")
                        .and_then(Value::as_str)
                        .ok_or("kb_outline requires artifact_id")?,
                ),
                "kb_read_chunk" => legacy.read_chunk(
                    scope,
                    args.get("artifact_id")
                        .and_then(Value::as_str)
                        .ok_or("kb_read_chunk requires artifact_id")?,
                    args.get("chunk_id").and_then(Value::as_i64),
                ),
                "kb_claims" => legacy.claims(
                    scope,
                    args.get("entity_id").and_then(Value::as_str),
                    args.get("artifact_id").and_then(Value::as_str),
                    args.get("limit").and_then(Value::as_u64).unwrap_or(120) as u32,
                ),
                "kb_search" => legacy.search(
                    scope,
                    args.get("query")
                        .and_then(Value::as_str)
                        .ok_or("kb_search requires query")?,
                    args.get("domain").and_then(Value::as_str),
                    args.get("limit").and_then(Value::as_u64).unwrap_or(8) as u32,
                    args.get("token_budget")
                        .and_then(Value::as_u64)
                        .unwrap_or(4000) as u32,
                ),
                "kb_evidence_bundle" => legacy.evidence_bundle(
                    scope,
                    args.get("entity_id")
                        .and_then(Value::as_str)
                        .ok_or("kb_evidence_bundle requires entity_id")?,
                    args.get("max_docs").and_then(Value::as_u64).unwrap_or(16) as u32,
                ),
                _ => Err(format!("unknown KB tool: {name}")),
            };
            return result.or_else(|reason| {
                if reason.starts_with("legacy KB offline:") || reason.contains("unable to open") {
                    let status = legacy.status(scope);
                    Ok(json!({"offline":true,"reason":reason,"provenance":status.provenance}))
                } else {
                    Err(reason)
                }
            });
        }
        Ok(json!({
            "offline": true,
            "reason": "native ut-kb and legacy KB are unavailable",
            "provenance": {
                "source": "offline",
                "freshness": "offline",
                "last_updated_at": null,
                "migration_epoch": "rust-v030",
                "scope": scope.as_str(),
                "capture_queue_pending": self
                    .home
                    .as_deref()
                    .map(super::sync::count_pending_capture)
                    .unwrap_or(0)
            }
        }))
    }
}

pub fn read_capture_stats(path: &Path) -> Option<super::CaptureStats> {
    if !path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    Some(super::CaptureStats {
        pending: conn
            .query_row(
                "SELECT count(*) FROM captures WHERE imported_at IS NULL",
                [],
                |r| r.get::<_, i64>(0),
            )
            .ok()? as u64,
        total: conn
            .query_row("SELECT count(*) FROM captures", [], |r| r.get::<_, i64>(0))
            .ok()? as u64,
    })
}

pub fn capture_pending(path: &Path) -> u64 {
    read_capture_stats(path).map_or(0, |stats| stats.pending)
}

pub fn router_from_home(home: &Path) -> KbRouter {
    let capture = super::sync::count_pending_capture(home);
    let native = NativeKbBridge::from_env_or(home, capture);
    let legacy = LegacyKbBridge::from_env_or(home).with_capture_pending(capture);
    KbRouter::new(Some(native), Some(legacy)).with_home(home)
}
