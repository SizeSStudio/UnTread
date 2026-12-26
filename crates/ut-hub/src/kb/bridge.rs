//! Safe read-only access to the legacy TS `kb.sqlite`.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Hub-computed KB ceiling. The string representation is the public MCP spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KbScope {
    Owner,
    NonSensitive,
    WorkOnly,
}

impl KbScope {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.unwrap_or("owner").trim() {
            "owner" | "owner_full" => Ok(Self::Owner),
            "non_sensitive" => Ok(Self::NonSensitive),
            "work_only" => Ok(Self::WorkOnly),
            _ => Err("invalid KB scope".to_owned()),
        }
    }

    pub fn allows(self, requested: Self) -> bool {
        matches!(
            (self, requested),
            (Self::Owner, _)
                | (Self::NonSensitive, Self::NonSensitive | Self::WorkOnly)
                | (Self::WorkOnly, Self::WorkOnly)
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::NonSensitive => "non_sensitive",
            Self::WorkOnly => "work_only",
        }
    }
}

/// Fail-closed matrix independent of the legacy database contents.
pub fn evaluate_kb_scope(
    caller_origin: &str,
    lane_domain: &str,
    self_scope: &str,
) -> Result<KbScope, String> {
    let owner = caller_origin == "owner";
    let job_like = matches!(
        caller_origin,
        "job" | "system" | "timer" | "summary" | "work_specialist" | "group"
    );
    let ceiling = if owner && lane_domain == "owner" && matches!(self_scope, "full" | "owner") {
        KbScope::Owner
    } else if job_like && lane_domain == "work" {
        KbScope::WorkOnly
    } else if owner && lane_domain == "owner" && matches!(self_scope, "item" | "non_sensitive") {
        KbScope::NonSensitive
    } else {
        return Err("KB access denied: unknown or external caller".to_owned());
    };
    Ok(ceiling)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BridgeFreshness {
    Live,
    Stale,
    Offline,
}

#[derive(Debug, Clone, Serialize)]
pub struct Provenance {
    pub source: &'static str,
    pub freshness: BridgeFreshness,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    pub last_updated_at: Option<String>,
    pub migration_epoch: String,
    pub scope: String,
    pub capture_queue_pending: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct KbCounts {
    pub entities: u64,
    pub documents: u64,
    pub chunks: u64,
    pub events: u64,
    pub claims: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BridgeStatus {
    pub available: bool,
    pub path: String,
    pub reason: Option<String>,
    pub provenance: Provenance,
    pub counts: KbCounts,
}

#[derive(Debug, Clone)]
pub struct LegacyKbBridge {
    path: PathBuf,
    vault_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    migration_epoch: String,
    capture_queue_pending: u64,
}

impl LegacyKbBridge {
    pub fn from_env_or(home: &Path) -> Self {
        let path = std::env::var_os("UT_LEGACY_KB_DB")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("legacy-kb").join("kb.sqlite"));
        let vault_dir = std::env::var_os("UT_LEGACY_KB_VAULT").map(PathBuf::from);
        Self {
            path,
            vault_dir,
            home: Some(home.to_path_buf()),
            migration_epoch: "rust-v030".into(),
            capture_queue_pending: 0,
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

    fn open(&self) -> rusqlite::Result<Connection> {
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.execute_batch("PRAGMA query_only = ON; PRAGMA busy_timeout = 2500;")?;
        Ok(conn)
    }

    fn last_updated(conn: &Connection) -> rusqlite::Result<Option<String>> {
        let mut values = Vec::new();
        for (table, column) in [
            ("entities", "updated_at"),
            ("artifacts", "mtime"),
            ("events", "ts"),
            ("claims", "updated_at"),
        ] {
            let sql = format!(
                "SELECT {column} FROM {table} WHERE {column} IS NOT NULL AND {column} != '' ORDER BY {column} DESC LIMIT 1"
            );
            if let Some(v) = conn
                .query_row(&sql, [], |r| r.get::<_, rusqlite::types::Value>(0))
                .optional()?
            {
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
        Ok(values.into_iter().max())
    }

    fn counts(&self, conn: &Connection, scope: KbScope) -> KbCounts {
        let count = |sql: String| {
            conn.query_row(&sql, [], |r| r.get::<_, i64>(0))
                .unwrap_or(0) as u64
        };
        let artifact = Self::artifact_sql(conn, scope, true);
        let mut event = Self::scoped_sql(scope, "e");
        if column(conn, "events", "artifact_id") {
            event.push_str(&format!(" AND (e.artifact_id IS NULL OR EXISTS(SELECT 1 FROM artifacts a WHERE a.id=e.artifact_id AND {artifact}))"));
        }
        if column(conn, "human_overrides", "verdict") {
            event.push_str(" AND NOT EXISTS(SELECT 1 FROM human_overrides h WHERE h.verdict='noise' AND h.target_key='event:'||e.id)");
        }
        KbCounts {
            entities: count(format!(
                "SELECT count(*) FROM entities e WHERE {}",
                Self::entity_scope_sql(scope, "e")
            )),
            documents: count(format!("SELECT count(*) FROM artifacts a WHERE {artifact}")),
            chunks: count(format!(
                "SELECT count(*) FROM chunks c JOIN artifacts a ON a.id=c.artifact_id WHERE {artifact}"
            )),
            events: count(format!("SELECT count(*) FROM events e WHERE {event}")),
            claims: count(format!(
                "SELECT count(*) FROM claims c WHERE {}",
                Self::claims_sql(conn, scope, false)
            )),
        }
    }

    fn lifecycle(conn: &Connection) -> String {
        if column(conn, "human_overrides", "pin_canonical")
            && column(conn, "artifacts", "doc_family_id")
        {
            ut_kb::curation::lifecycle_sql("a", true)
        } else if column(conn, "human_overrides", "override_lifecycle")
            && column(conn, "human_overrides", "pin_canonical")
        {
            "COALESCE((SELECT CASE WHEN pin_canonical=1 THEN 'canonical' ELSE override_lifecycle END FROM human_overrides WHERE target_key IN ('doc:'||a.id,'artifact:'||a.id,a.id) ORDER BY pin_canonical DESC,target_key LIMIT 1),a.lifecycle_status)".into()
        } else {
            "a.lifecycle_status".into()
        }
    }

    fn artifact_sql(conn: &Connection, scope: KbScope, current: bool) -> String {
        let mut sql = Self::scoped_sql(scope, "a");
        if column(conn, "human_overrides", "verdict") {
            sql.push_str(&format!(" AND NOT {}", ut_kb::curation::noise_sql("a")));
        }
        if current {
            sql.push_str(&format!(" AND ({})='canonical'", Self::lifecycle(conn)));
        }
        sql
    }

    fn claims_sql(conn: &Connection, scope: KbScope, bundle: bool) -> String {
        let mut sql = Self::scoped_sql(scope, "c");
        let mut source = Self::artifact_sql(conn, scope, true);
        if bundle {
            source.push_str(" AND a.sensitivity!='private_self' AND a.kind NOT IN ('feishu_mail','feishu_dm','feishu_chat')");
        }
        if column(conn, "human_overrides", "verdict") {
            sql.push_str(" AND NOT EXISTS(SELECT 1 FROM human_overrides h WHERE h.verdict='noise' AND h.target_key='claim:'||c.id)");
        }
        format!(
            "{sql} AND c.status IN ('active','disputed') AND COALESCE(c.superseded_by,'')='' AND (c.source_artifact IS NULL OR EXISTS(SELECT 1 FROM artifacts a WHERE a.id=c.source_artifact AND {source}))"
        )
    }

    fn revision(conn: &Connection, scope: KbScope, id: &str) -> Result<Value, String> {
        let next = if column(conn, "artifacts", "superseded_by") {
            let mut visible = Self::scoped_sql(scope, "s");
            if column(conn, "human_overrides", "verdict") {
                visible.push_str(&format!(" AND NOT {}", ut_kb::curation::noise_sql("s")));
            }
            format!(
                "CASE WHEN EXISTS(SELECT 1 FROM artifacts s WHERE s.id=a.superseded_by AND {visible}) THEN a.superseded_by END"
            )
        } else {
            "NULL".into()
        };
        conn.query_row(&format!("SELECT {},{next},{} FROM artifacts a WHERE a.id=? AND {}",Self::lifecycle(conn),legacy_version(conn),Self::artifact_sql(conn,scope,false)),[id],|r|{
            let state:String=r.get(0)?;
            Ok(json!({"lifecycle":state,"historical":state!="canonical","superseded_by":r.get::<_,Option<String>>(1)?,"version":r.get::<_,String>(2)?}))
        }).optional().map_err(|e|e.to_string())?.ok_or_else(||"artifact not found or outside scope".to_owned())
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
            source: "legacy_ts",
            freshness: if freshness == BridgeFreshness::Live {
                BridgeFreshness::Stale
            } else {
                freshness
            },
            stale_reason: (freshness != BridgeFreshness::Offline).then(|| "legacy_snapshot".into()),
            last_updated_at: last,
            migration_epoch: self.migration_epoch.clone(),
            scope: scope.as_str().into(),
            capture_queue_pending,
        }
    }

    pub fn status(&self, scope: KbScope) -> BridgeStatus {
        match self
            .open()
            .and_then(|c| Self::last_updated(&c).map(|l| (c, l)))
        {
            Ok((conn, last)) => BridgeStatus {
                available: true,
                path: self.path.display().to_string(),
                reason: None,
                provenance: self.provenance(scope, BridgeFreshness::Live, last),
                counts: self.counts(&conn, scope),
            },
            Err(e) => BridgeStatus {
                available: false,
                path: self.path.display().to_string(),
                reason: Some(format!("legacy KB offline: {e}")),
                provenance: self.provenance(scope, BridgeFreshness::Offline, None),
                counts: Default::default(),
            },
        }
    }

    fn scoped_sql(scope: KbScope, alias: &str) -> String {
        match scope {
            KbScope::Owner => "1=1".to_owned(),
            KbScope::NonSensitive => format!(
                "{alias}.sensitivity != 'private_self' AND {alias}.domain NOT IN ('study:personal','self') AND {alias}.domain NOT LIKE 'personal:%' AND {alias}.domain NOT LIKE 'study:%'"
            ),
            KbScope::WorkOnly => format!(
                "({alias}.domain = 'work' OR {alias}.domain LIKE 'work:%') AND {alias}.sensitivity IN ('standard','public_work')"
            ),
        }
    }

    fn entity_scope_sql(scope: KbScope, alias: &str) -> String {
        match scope {
            KbScope::Owner => "1=1".to_owned(),
            KbScope::NonSensitive => format!(
                "{alias}.domain NOT IN ('study:personal','self') AND {alias}.domain NOT LIKE 'personal:%' AND {alias}.domain NOT LIKE 'study:%'"
            ),
            KbScope::WorkOnly => {
                format!("({alias}.domain = 'work' OR {alias}.domain LIKE 'work:%')")
            }
        }
    }

    fn envelope(&self, scope: KbScope, data: Value, last: Option<String>) -> Value {
        json!({ "provenance": self.provenance(scope, BridgeFreshness::Live, last), "data": data })
    }

    pub fn overview(&self, scope: KbScope) -> Result<Value, String> {
        let conn = self.open().map_err(|e| format!("legacy KB offline: {e}"))?;
        let counts = self.counts(&conn, scope);
        let data = json!({"entities":counts.entities,"artifacts":counts.documents,"chunks":counts.chunks,"events":counts.events,"claims":counts.claims,"last_updated_at":Self::last_updated(&conn).ok().flatten()});
        Ok(self.envelope(scope, data, Self::last_updated(&conn).ok().flatten()))
    }

    pub fn browse(
        &self,
        scope: KbScope,
        entity: Option<&str>,
        domain: Option<&str>,
        kind: Option<&str>,
        lifecycle: Option<&str>,
        limit: u32,
    ) -> Result<Value, String> {
        let conn = self.open().map_err(|e| format!("legacy KB offline: {e}"))?;
        let mut where_sql = vec![Self::artifact_sql(&conn, scope, false)];
        let mut args: Vec<String> = Vec::new();
        if let Some(v) = entity.filter(|x| !x.is_empty()) {
            where_sql.push("a.entity_id = ?".into());
            args.push(v.into());
        }
        if let Some(v) = domain.filter(|x| !x.is_empty()) {
            where_sql.push("a.domain = ?".into());
            args.push(v.into());
        }
        if let Some(v) = kind.filter(|x| !x.is_empty()) {
            where_sql.push("a.kind = ?".into());
            args.push(v.into());
        }
        let state = Self::lifecycle(&conn);
        where_sql.push(format!("({state}) = ?"));
        args.push(lifecycle.unwrap_or("canonical").into());
        let mut st = conn.prepare(&format!("SELECT id, kind, domain, entity_id, title, summary, uri, mtime, {state}, vault_status FROM artifacts a WHERE {} ORDER BY mtime DESC LIMIT ?", where_sql.join(" AND "))).map_err(|e| e.to_string())?;
        let mut values: Vec<&dyn rusqlite::ToSql> =
            args.iter().map(|a| a as &dyn rusqlite::ToSql).collect();
        let cap = limit.clamp(1, 100);
        values.push(&cap);
        let rows = st.query_map(rusqlite::params_from_iter(values), |r| Ok(json!({"id": r.get::<_,String>(0)?, "kind":r.get::<_,String>(1)?, "domain":r.get::<_,String>(2)?, "entity_id":r.get::<_,Option<String>>(3)?, "title":r.get::<_,String>(4)?, "summary":r.get::<_,String>(5)?, "uri":r.get::<_,String>(6)?, "mtime":r.get::<_,i64>(7)?, "lifecycle_status":r.get::<_,String>(8)?, "vault_status":r.get::<_,String>(9)?}))).map_err(|e| e.to_string())?;
        let rows: Result<Vec<_>, _> = rows.collect();
        Ok(self.envelope(
            scope,
            json!({"artifacts": rows.map_err(|e| e.to_string())?}),
            Self::last_updated(&conn).ok().flatten(),
        ))
    }

    pub fn outline(&self, scope: KbScope, artifact_id: &str) -> Result<Value, String> {
        let conn = self.open().map_err(|e| format!("legacy KB offline: {e}"))?;
        let conn = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let revision = Self::revision(&conn, scope, artifact_id)?;
        let s = Self::artifact_sql(&conn, scope, false);
        let mut art = conn.query_row(&format!("SELECT a.id,a.title,a.kind,a.domain,a.uri,a.parsed_chars,a.headings_json,a.lifecycle_status,a.vault_status,a.blob_key FROM artifacts a WHERE a.id=? AND {s}"), [artifact_id], |r| Ok(json!({"id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,"kind":r.get::<_,String>(2)?,"domain":r.get::<_,String>(3)?,"uri":r.get::<_,String>(4)?,"parsed_chars":r.get::<_,i64>(5)?,"headings":serde_json::from_str::<Value>(&r.get::<_,String>(6)?).unwrap_or(json!([])),"lifecycle_status":r.get::<_,String>(7)?,"vault_status":r.get::<_,String>(8)?,"vault_available":self.vault_dir.as_ref().is_some_and(|p| p.exists()) && r.get::<_,String>(9).map(|x| !x.is_empty()).unwrap_or(false)}))).optional().map_err(|e| e.to_string())?.ok_or_else(|| "artifact not found or outside scope".to_owned())?;
        art["lifecycle_status"] = revision["lifecycle"].clone();
        art["version"] = revision["version"].clone();
        art["historical"] = revision["historical"].clone();
        art["superseded_by"] = revision["superseded_by"].clone();
        let mut st = conn.prepare("SELECT cid,ord,heading,est_tokens,substr(raw_text,1,120) FROM chunks WHERE artifact_id=? ORDER BY ord").map_err(|e| e.to_string())?;
        let chunks: Result<Vec<_>, _> = st.query_map([artifact_id], |r| Ok(json!({"cid":r.get::<_,i64>(0)?,"ord":r.get::<_,i64>(1)?,"heading":r.get::<_,String>(2)?,"est_tokens":r.get::<_,i64>(3)?,"preview":r.get::<_,String>(4)?}))).map_err(|e| e.to_string())?.collect();
        Ok(self.envelope(
            scope,
            json!({"artifact":art,"chunks":chunks.map_err(|e| e.to_string())?}),
            Self::last_updated(&conn).ok().flatten(),
        ))
    }

    pub fn read_chunk(
        &self,
        scope: KbScope,
        artifact_id: &str,
        chunk_id: Option<i64>,
    ) -> Result<Value, String> {
        let conn = self.open().map_err(|e| format!("legacy KB offline: {e}"))?;
        let conn = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let revision = Self::revision(&conn, scope, artifact_id)?;
        let s = Self::artifact_sql(&conn, scope, false);
        let sql = if chunk_id.is_some() {
            format!(
                "SELECT c.cid,c.ord,c.heading,c.raw_text FROM chunks c JOIN artifacts a ON a.id=c.artifact_id WHERE c.artifact_id=? AND c.cid=? AND {s}"
            )
        } else {
            format!(
                "SELECT c.cid,c.ord,c.heading,c.raw_text FROM chunks c JOIN artifacts a ON a.id=c.artifact_id WHERE c.artifact_id=? AND {s} ORDER BY c.ord LIMIT 2"
            )
        };
        let mut st = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows: Result<Vec<_>, _> = if let Some(cid) = chunk_id {
            st.query_map(params![artifact_id,cid], |r| Ok(json!({"cid":r.get::<_,i64>(0)?,"ord":r.get::<_,i64>(1)?,"heading":r.get::<_,String>(2)?,"raw_text":r.get::<_,String>(3)?}))).map_err(|e| e.to_string())?.collect()
        } else {
            st.query_map([artifact_id], |r| Ok(json!({"cid":r.get::<_,i64>(0)?,"ord":r.get::<_,i64>(1)?,"heading":r.get::<_,String>(2)?,"raw_text":r.get::<_,String>(3)?}))).map_err(|e| e.to_string())?.collect()
        };
        Ok(self.envelope(
            scope,
            json!({"artifact_id":artifact_id,"artifact":revision,"chunks":rows.map_err(|e|e.to_string())?}),
            Self::last_updated(&conn).ok().flatten(),
        ))
    }

    pub fn claims(
        &self,
        scope: KbScope,
        entity_id: Option<&str>,
        artifact_id: Option<&str>,
        limit: u32,
    ) -> Result<Value, String> {
        let conn = self.open().map_err(|e| format!("legacy KB offline: {e}"))?;
        let s = Self::claims_sql(&conn, scope, false);
        let mut sql = format!(
            "SELECT c.id,c.domain,c.entity_id,c.topic,c.text,c.status,c.doc_date,c.superseded_by,c.source_artifact,c.updated_at FROM claims c WHERE {s}"
        );
        let mut args = Vec::new();
        if let Some(id) = entity_id {
            sql.push_str(" AND c.entity_id=?");
            args.push(id);
        }
        if let Some(id) = artifact_id {
            sql.push_str(" AND c.source_artifact=?");
            args.push(id);
        }
        sql.push_str(" ORDER BY CASE c.status WHEN 'active' THEN 0 WHEN 'disputed' THEN 1 ELSE 2 END,c.doc_date DESC LIMIT ?");
        let cap = limit.clamp(1, 200);
        let mut vals: Vec<&dyn rusqlite::ToSql> =
            args.iter().map(|x| x as &dyn rusqlite::ToSql).collect();
        vals.push(&cap);
        let mut st = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows: Result<Vec<_>,_>=st.query_map(rusqlite::params_from_iter(vals),|r|Ok(json!({"id":r.get::<_,i64>(0)?,"domain":r.get::<_,String>(1)?,"entity_id":r.get::<_,Option<String>>(2)?,"topic":r.get::<_,String>(3)?,"text":r.get::<_,String>(4)?,"status":r.get::<_,String>(5)?,"doc_date":r.get::<_,String>(6)?,"superseded_by":r.get::<_,Option<String>>(7)?,"source_artifact":r.get::<_,Option<String>>(8)?,"updated_at":r.get::<_,String>(9)?}))).map_err(|e|e.to_string())?.collect();
        Ok(self.envelope(
            scope,
            json!({"claims":rows.map_err(|e|e.to_string())?}),
            Self::last_updated(&conn).ok().flatten(),
        ))
    }

    pub fn search(
        &self,
        scope: KbScope,
        query: &str,
        domain: Option<&str>,
        limit: u32,
        token_budget: u32,
    ) -> Result<Value, String> {
        let conn = self.open().map_err(|e| format!("legacy KB offline: {e}"))?;
        let tokens = ut_kb::search::cjk_tokens(query);
        if tokens.is_empty() {
            return Ok(self.envelope(
                scope,
                json!({"query":query,"hits":[],"completeness":"empty query"}),
                Self::last_updated(&conn).ok().flatten(),
            ));
        }
        let expr = tokens
            .iter()
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        let s = Self::artifact_sql(&conn, scope, true);
        let version = legacy_version(&conn);
        let mut sql = format!(
            "SELECT c.cid,c.artifact_id,c.heading,c.raw_text,a.title,a.kind,a.domain,a.uri,c.est_tokens,{version} FROM chunks_fts JOIN chunks c ON c.cid=chunks_fts.rowid JOIN artifacts a ON a.id=c.artifact_id WHERE chunks_fts MATCH ? AND {s}"
        );
        if domain.is_some() {
            sql.push_str(" AND a.domain=?");
        }
        sql.push_str(" ORDER BY bm25(chunks_fts,4.5,1.0) LIMIT ?");
        let cap = limit.clamp(1, 50) + 1;
        let mut st = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let mut rows = if let Some(d) = domain {
            st.query_map(params![expr, d, cap], hit)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        } else {
            st.query_map(params![expr, cap], hit)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        let mut reasons = vec!["legacy_snapshot"];
        if rows.len() == cap as usize {
            rows.pop();
            reasons.push("limit");
        }
        let mut used = 0u64;
        rows.retain(|x| {
            let cost = x["est_tokens"].as_u64().unwrap_or(0);
            if token_budget > 0 && cost > u64::from(token_budget) - used {
                if !reasons.contains(&"token_budget") {
                    reasons.push("token_budget");
                }
                return false;
            }
            used = used.saturating_add(cost);
            true
        });
        Ok(self.envelope(scope,json!({"query":query,"hits":rows,"completeness":"partial","reasons":reasons,"used_tokens":used,"token_budget":token_budget}),Self::last_updated(&conn).ok().flatten()))
    }

    pub fn evidence_bundle(
        &self,
        scope: KbScope,
        entity_id: &str,
        max_docs: u32,
    ) -> Result<Value, String> {
        let conn = self.open().map_err(|e| format!("legacy KB offline: {e}"))?;
        let ent: Option<(String, String, String, String, String)> = conn
            .query_row(
                &format!(
                    "SELECT id,kind,domain,name,summary FROM entities e WHERE e.id=? AND {}",
                    Self::entity_scope_sql(scope, "e")
                ),
                [entity_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((id, kind, domain, name, summary)) = ent else {
            return Ok(self.envelope(
                scope,
                json!({"entity":null,"docs":[],"claims":[],"events":[]}),
                Self::last_updated(&conn).ok().flatten(),
            ));
        };
        if domain == "study:personal" {
            return Ok(self.envelope(
                scope,
                json!({"entity":null,"docs":[],"claims":[],"events":[]}),
                Self::last_updated(&conn).ok().flatten(),
            ));
        }
        let mut st=conn.prepare(&format!("SELECT id,title,kind,doc_class,mtime,summary,headings_json,uri FROM artifacts a WHERE a.entity_id=? AND a.sensitivity!='private_self' AND a.kind NOT IN ('feishu_mail','feishu_chat','feishu_dm') AND {} ORDER BY mtime DESC LIMIT ?",Self::artifact_sql(&conn,scope,true))).map_err(|e|e.to_string())?;
        let docs:Result<Vec<_>,_>=st.query_map(params![id,max_docs.clamp(1,50)],|r|Ok(json!({"artifact_id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,"kind":r.get::<_,String>(2)?,"doc_class":r.get::<_,String>(3)?,"mtime":r.get::<_,i64>(4)?,"summary":r.get::<_,String>(5)?,"headings":serde_json::from_str::<Value>(&r.get::<_,String>(6)?).unwrap_or(json!([])),"uri":r.get::<_,String>(7)?}))).map_err(|e|e.to_string())?.collect();
        let claims=conn.prepare(&format!("SELECT c.id,c.topic,c.text,c.status,c.doc_date,c.source_artifact FROM claims c WHERE c.entity_id=? AND c.status IN ('active','disputed') AND c.sensitivity!='private_self' AND {} ORDER BY c.doc_date DESC LIMIT 25",Self::claims_sql(&conn,scope,true))).map_err(|e|e.to_string())?.query_map([entity_id],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"topic":r.get::<_,String>(1)?,"text":r.get::<_,String>(2)?,"status":r.get::<_,String>(3)?,"doc_date":r.get::<_,String>(4)?,"source_artifact":r.get::<_,Option<String>>(5)?}))).map_err(|e|e.to_string())?.collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())?;
        Ok(self.envelope(scope,json!({"entity":{"id":id,"kind":kind,"domain":domain,"name":name,"summary":summary},"docs":docs.map_err(|e|e.to_string())?,"claims":claims,"events":[]}),Self::last_updated(&conn).ok().flatten()))
    }
}

fn column(conn: &Connection, table: &str, name: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
        params![table, name],
        |r| r.get(0),
    )
    .unwrap_or(false)
}

fn legacy_version(conn: &Connection) -> String {
    let mut values = vec![];
    for col in ["content_sha256", "blob_sha256"] {
        if column(conn, "artifacts", col) {
            values.push(format!("NULLIF(a.{col},'')"));
        }
    }
    values.push("'mtime:'||a.mtime".into());
    format!("'legacy:'||COALESCE({},'unknown')", values.join(","))
}

fn hit(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let text: String = r.get(3)?;
    let cost = r.get::<_, i64>(8)?;
    let cost = if cost > 0 {
        cost
    } else {
        ut_kb::search::estimate_tokens(&text).max(1)
    };
    let snippet = text.chars().take(280).collect::<String>();
    Ok(
        json!({"chunk_id":r.get::<_,i64>(0)?,"artifact_id":r.get::<_,String>(1)?,"heading":r.get::<_,String>(2)?,"snippet":snippet,"title":r.get::<_,String>(4)?,"kind":r.get::<_,String>(5)?,"domain":r.get::<_,String>(6)?,"uri":r.get::<_,String>(7)?,"est_tokens":cost,"version":r.get::<_,String>(9)?,"lifecycle":"canonical"}),
    )
}
