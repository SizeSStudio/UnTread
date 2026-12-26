//! Native-first KB routing with an explicit legacy fallback.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params_from_iter};
use serde_json::{Value, json};

use super::{BridgeFreshness, KbCounts, KbScope, LegacyKbBridge, Provenance};
use ut_kb::model::{AccessScope, Lifecycle};
use ut_kb::policy::{ScopePolicy, ScopeTable};
use ut_kb::runtime_config::UtRuntimeConfig;
use ut_kb::store::ReadPool;
use ut_kb::{decisions, ontology, pending, search};

#[derive(Debug, Clone)]
pub struct NativeKbBridge {
    path: PathBuf,
    vault_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    migration_epoch: String,
    capture_queue_pending: u64,
    policy: ScopePolicy,
    runtime_config: UtRuntimeConfig,
}

#[derive(Debug, Clone)]
pub struct KbRouter {
    native: Option<Arc<NativeKbBridge>>,
    legacy: Option<Arc<LegacyKbBridge>>,
    home: Option<PathBuf>,
}

impl From<KbScope> for AccessScope {
    fn from(scope: KbScope) -> Self {
        match scope {
            KbScope::Owner => Self::Owner,
            KbScope::NonSensitive => Self::NonSensitive,
            KbScope::WorkOnly => Self::WorkOnly,
        }
    }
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
            policy: ScopePolicy::default(),
            runtime_config: UtRuntimeConfig::default(),
        }
    }

    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            vault_dir: None,
            home: None,
            migration_epoch: "rust-v030".into(),
            capture_queue_pending: 0,
            policy: ScopePolicy::default(),
            runtime_config: UtRuntimeConfig::default(),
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

    pub fn with_policy(mut self, policy: ScopePolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_runtime_config(mut self, cfg: UtRuntimeConfig) -> Self {
        self.runtime_config = cfg;
        self
    }

    pub fn policy(&self) -> &ScopePolicy {
        &self.policy
    }

    pub fn runtime_config(&self) -> &UtRuntimeConfig {
        &self.runtime_config
    }

    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read_pool(&self) -> Result<ReadPool, String> {
        self.pool()
    }

    fn pool(&self) -> Result<ReadPool, String> {
        ReadPool::open(&self.path).map_err(|e| format!("native KB offline: {e}"))
    }

    fn source_state(&self, conn: &Connection, scope: KbScope) -> Result<Provenance, String> {
        let art_f = self
            .policy
            .sql_filter(scope.into(), ScopeTable::Artifacts, "a");
        let sql = format!(
            "SELECT MAX(CAST(last_indexed_at AS INTEGER)),MAX(CASE WHEN NULLIF(stale_reason,'') IS NOT NULL THEN 'source_unhealthy' WHEN last_indexed_at IS NULL OR last_successful_sync_at IS NULL THEN 'sync_unknown' END),COUNT(*)
             FROM freshness f WHERE EXISTS(SELECT 1 FROM artifacts a WHERE a.mount_id=f.id AND {})
             OR NOT EXISTS(SELECT 1 FROM artifacts a WHERE a.mount_id=f.id)",
            art_f.sql
        );
        let (last, stale, count): (Option<i64>, Option<String>, i64) = conn
            .query_row(&sql, params_from_iter(art_f.params.clone()), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(|e| e.to_string())?;
        let unknown: bool = conn
            .query_row(
                &format!(
                    "SELECT EXISTS(
                        SELECT 1 FROM artifacts a
                        WHERE {}
                          AND a.lifecycle != 'legacy'
                          AND a.lifecycle_source NOT IN ('legacy_import', 'migration_v5_worktree_cleanup')
                          AND NOT EXISTS(SELECT 1 FROM freshness f WHERE f.id=a.mount_id)
                    )",
                    art_f.sql
                ),
                params_from_iter(art_f.params),
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let mut provenance =
            self.provenance(scope, BridgeFreshness::Live, last.map(|v| v.to_string()));
        provenance.stale_reason = stale
            .or_else(|| (count == 0 || unknown).then(|| "sync_unknown".into()))
            .or_else(|| (provenance.capture_queue_pending > 0).then(|| "capture_pending".into()));
        if provenance.stale_reason.is_some() {
            provenance.freshness = BridgeFreshness::Stale;
        }
        Ok(provenance)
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
            stale_reason: None,
            last_updated_at: last,
            migration_epoch: self.migration_epoch.clone(),
            scope: scope.as_str().into(),
            capture_queue_pending,
        }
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
            let provenance = self.source_state(&conn, scope)?;
            let overview = search::overview_with_policy(&pool, scope.into(), &self.policy)
                .map_err(|e| e.to_string())?;
            Ok((overview, provenance))
        });
        match result {
            Ok((o, provenance)) => super::BridgeStatus {
                available: true,
                path: self.path.display().to_string(),
                reason: provenance.stale_reason.clone(),
                provenance,
                counts: KbCounts {
                    entities: o.entities,
                    documents: o.artifacts,
                    chunks: o.chunks,
                    events: o.events,
                    claims: o.claims,
                },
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
        let native_scope = scope.into();
        let expected = args
            .get("expected_version")
            .map(|v| v.as_str().ok_or("invalid expected_version"))
            .transpose()?;
        self.with_query(|pool, conn| {
            let provenance = self.source_state(conn, scope)?;
            let mut revision = None;
            let mut data = match name {
                "kb_overview" => serde_json::to_value(
                    search::overview_with_policy(pool, native_scope, &self.policy)
                        .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_search" => serde_json::to_value(
                    search::search_with_policy(
                        pool,
                        native_scope,
                        &self.policy,
                        args.get("query")
                            .and_then(Value::as_str)
                            .ok_or("kb_search requires query")?,
                        args.get("domain").and_then(Value::as_str),
                        u32_arg(args, "limit", 8),
                        args.get("token_budget")
                            .and_then(Value::as_i64)
                            .unwrap_or(4000),
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_recent" => serde_json::to_value(
                    search::recent_with_policy(
                        pool,
                        native_scope,
                        &self.policy,
                        &search::RecentQuery {
                            days: args.get("days").and_then(Value::as_u64).unwrap_or(7),
                            category: args.get("category").and_then(Value::as_str),
                            domain: args.get("domain").and_then(Value::as_str),
                            entity_id: args.get("entity_id").and_then(Value::as_str),
                            include_legacy: args
                                .get("include_legacy")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            include_superseded: args
                                .get("include_superseded")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            include_drafts: args
                                .get("include_drafts")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            limit: u32_arg(args, "limit", 20),
                            now_ms: None,
                        },
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_timeline" => serde_json::to_value(
                    search::timeline_with_policy(
                        pool,
                        native_scope,
                        &self.policy,
                        &search::TimelineQuery {
                            kind: args.get("kind").and_then(Value::as_str),
                            agent: args.get("agent").and_then(Value::as_str),
                            domain: args.get("domain").and_then(Value::as_str),
                            entity_id: args.get("entity_id").and_then(Value::as_str),
                            decisions_only: args
                                .get("decisions_only")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            query: args
                                .get("query")
                                .and_then(Value::as_str)
                                .or_else(|| args.get("q").and_then(Value::as_str)),
                            include_legacy: args
                                .get("include_legacy")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            include_superseded: args
                                .get("include_superseded")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            include_drafts: args
                                .get("include_drafts")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            limit: u32_arg(args, "limit", 40),
                        },
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_views" => serde_json::to_value(
                    search::views_with_policy(
                        pool,
                        native_scope,
                        &self.policy,
                        args.get("topic").and_then(Value::as_str),
                        args.get("observer").and_then(Value::as_str),
                        args.get("domain").and_then(Value::as_str),
                        u32_arg(args, "limit", 120),
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_browse" => {
                    let mut entity_id = args
                        .get("entity_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let mut domain = args
                        .get("domain")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if entity_id.is_none()
                        && domain.is_none()
                        && let Some(target) = args
                            .get("target")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        let art_f =
                            self.policy
                                .sql_filter(native_scope, ScopeTable::Artifacts, "a");
                        let mut art_params = Vec::with_capacity(art_f.params.len() + 1);
                        art_params.push(SqlValue::Text(target.to_owned()));
                        art_params.extend(art_f.params);
                        let is_domain: bool = conn
                            .query_row(
                                &format!(
                                    "SELECT EXISTS(SELECT 1 FROM artifacts a WHERE a.domain = ? AND {})",
                                    art_f.sql
                                ),
                                params_from_iter(art_params),
                                |r| r.get(0),
                            )
                            .map_err(|e| e.to_string())?;
                        if is_domain {
                            domain = Some(target.to_owned());
                        } else {
                            let ent_f =
                                self.policy
                                    .sql_filter(native_scope, ScopeTable::Entities, "e");
                            let mut ent_params = Vec::with_capacity(ent_f.params.len() + 2);
                            ent_params.push(SqlValue::Text(target.to_owned()));
                            ent_params.push(SqlValue::Text(target.to_owned()));
                            ent_params.extend(ent_f.params);
                            let matched_entity: Option<String> = conn
                                .query_row(
                                    &format!(
                                        "SELECT e.id FROM entities e WHERE (e.id = ? OR lower(e.name) = lower(?)) AND {} LIMIT 1",
                                        ent_f.sql
                                    ),
                                    params_from_iter(ent_params),
                                    |r| r.get(0),
                                )
                                .optional()
                                .map_err(|e| e.to_string())?;
                            entity_id = Some(matched_entity.unwrap_or_else(|| target.to_owned()));
                        }
                    }
                    serde_json::to_value(
                        search::browse_with_policy(
                            pool,
                            native_scope,
                            &self.policy,
                            entity_id.as_deref(),
                            domain.as_deref(),
                            args.get("kind").and_then(Value::as_str),
                            args.get("lifecycle")
                                .and_then(Value::as_str)
                                .map(Lifecycle::parse),
                            u32_arg(args, "limit", 30),
                        )
                        .map_err(|e| e.to_string())?,
                    )
                    .map_err(|e| e.to_string())?
                }
                "kb_outline" => serde_json::to_value(
                    search::outline_version_with_policy(
                        pool,
                        native_scope,
                        &self.policy,
                        args.get("artifact_id")
                            .and_then(Value::as_str)
                            .ok_or("kb_outline requires artifact_id")?,
                        expected,
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?,
                "kb_read_chunk" => {
                    let result = search::read_chunk_version_with_policy(
                        pool,
                        native_scope,
                        &self.policy,
                        args.get("artifact_id")
                            .and_then(Value::as_str)
                            .ok_or("kb_read_chunk requires artifact_id")?,
                        args.get("chunk_id").and_then(Value::as_i64),
                        expected,
                    )
                    .map_err(|e| e.to_string())?;
                    if let Some((rev, chunks)) = result {
                        revision = Some(rev);
                        json!(chunks)
                    } else {
                        json!([])
                    }
                }
                "kb_claims" => {
                    let has_extended = args.get("topic").is_some()
                        || args.get("status").is_some()
                        || args.get("include_rejected").is_some()
                        || args.get("domain").is_some()
                        || args.get("include_legacy").is_some()
                        || args.get("include_superseded").is_some()
                        || args.get("include_drafts").is_some();
                    if has_extended {
                        serde_json::to_value(
                            search::claims_filtered_with_policy(
                                pool,
                                native_scope,
                                &self.policy,
                                &search::ClaimsQuery {
                                    topic: args.get("topic").and_then(Value::as_str),
                                    status: args.get("status").and_then(Value::as_str),
                                    include_rejected: args
                                        .get("include_rejected")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(true),
                                    domain: args.get("domain").and_then(Value::as_str),
                                    entity_id: args.get("entity_id").and_then(Value::as_str),
                                    artifact_id: args.get("artifact_id").and_then(Value::as_str),
                                    include_legacy: args
                                        .get("include_legacy")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                    include_superseded: args
                                        .get("include_superseded")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                    include_drafts: args
                                        .get("include_drafts")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                    limit: u32_arg(args, "limit", 120),
                                },
                            )
                            .map_err(|e| e.to_string())?,
                        )
                        .map_err(|e| e.to_string())?
                    } else {
                        serde_json::to_value(
                            search::claims_with_policy(
                                pool,
                                native_scope,
                                &self.policy,
                                args.get("entity_id").and_then(Value::as_str),
                                args.get("artifact_id").and_then(Value::as_str),
                                u32_arg(args, "limit", 120),
                            )
                            .map_err(|e| e.to_string())?,
                        )
                        .map_err(|e| e.to_string())?
                    }
                }
                "kb_evidence_bundle" => search::evidence_bundle_with_policy(
                    pool,
                    native_scope,
                    &self.policy,
                    args.get("entity_id")
                        .and_then(Value::as_str)
                        .ok_or("kb_evidence_bundle requires entity_id")?,
                    u32_arg(args, "max_docs", 16),
                )
                .map_err(|e| e.to_string())?,
                "kb_entity" => {
                    let target = args
                        .get("entity_id")
                        .and_then(Value::as_str)
                        .or_else(|| args.get("query").and_then(Value::as_str))
                        .ok_or("kb_entity requires entity_id or query")?;
                    let limit = u32_arg(args, "limit", 25);
                    let include_inferred = args
                        .get("include_inferred")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let card = ontology::entity_card_with_policy(
                        pool,
                        native_scope,
                        &self.policy,
                        target,
                        limit,
                        include_inferred,
                    )
                    .map_err(|e| e.to_string())?;
                    let mut val = serde_json::to_value(&card).map_err(|e| e.to_string())?;
                    // Owner-only private person profile (birth / Bazi / comm_style from self/people.yaml).
                    if scope == KbScope::Owner
                        && let Some(ref c) = card
                        && c.entity.kind == "person"
                        && let Some(home) = self.home.as_deref()
                    {
                        let profiles = super::person_profiles::load_owner_profiles(home);
                        if let Some(p) = super::person_profiles::match_profile(
                            &profiles,
                            &c.entity.id,
                            &c.entity.name,
                            &c.entity.aliases,
                        ) && let Some(obj) = val.as_object_mut()
                        {
                            obj.insert(
                                "private_profile".into(),
                                serde_json::to_value(p).map_err(|e| e.to_string())?,
                            );
                        }
                    }
                    val
                }
                "kb_graph" => {
                    let start = args
                        .get("entity_id")
                        .and_then(Value::as_str)
                        .or_else(|| args.get("query").and_then(Value::as_str))
                        .ok_or("kb_graph requires entity_id or query")?;
                    let target = args.get("target_entity_id").and_then(Value::as_str);
                    let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(1) as u8;
                    let include_inferred = args
                        .get("include_inferred")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let limit = u32_arg(args, "limit", 40);
                    let rels: Option<Vec<String>> = args
                        .get("rel_types")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .filter(|v: &Vec<String>| !v.is_empty());
                    serde_json::to_value(
                        ontology::graph_view_with_policy(
                            pool,
                            native_scope,
                            &self.policy,
                            &ontology::GraphQuery {
                                start,
                                target,
                                depth,
                                rel_filter: rels.as_deref(),
                                include_inferred,
                                limit,
                            },
                        )
                        .map_err(|e| e.to_string())?,
                    )
                    .map_err(|e| e.to_string())?
                }
                "kb_people" => {
                    let list = ontology::people_directory_filtered_with_policy(
                        pool,
                        native_scope,
                        &self.policy,
                        &ut_kb::PeopleDirectoryFilter {
                            query: args.get("query").and_then(Value::as_str),
                            status: args.get("status").and_then(Value::as_str),
                            tag: args.get("tag").and_then(Value::as_str),
                            project: args.get("project").and_then(Value::as_str),
                            org: args.get("org").and_then(Value::as_str),
                            limit: u32_arg(args, "limit", 30),
                            today: None,
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    let mut val = serde_json::to_value(&list).map_err(|e| e.to_string())?;
                    if scope == KbScope::Owner
                        && let Some(home) = self.home.as_deref()
                        && let Some(arr) = val.as_array_mut()
                    {
                        let profiles = super::person_profiles::load_owner_profiles(home);
                        if !profiles.is_empty() {
                            for (item, person) in arr.iter_mut().zip(list.iter()) {
                                if let Some(p) = super::person_profiles::match_profile(
                                    &profiles,
                                    &person.id,
                                    &person.name,
                                    &person.aliases,
                                ) && let Some(obj) = item.as_object_mut()
                                {
                                    obj.insert(
                                        "private_profile".into(),
                                        serde_json::to_value(p).map_err(|e| e.to_string())?,
                                    );
                                }
                            }
                        }
                    }
                    val
                }
                "ut_context_pack" => {
                    let topic = args
                        .get("topic")
                        .and_then(Value::as_str)
                        .ok_or("ut_context_pack requires topic")?;
                    let pack = decisions::build_context_pack(
                        pool,
                        self.home.as_deref().or_else(|| self.path.parent()),
                        native_scope,
                        &self.policy,
                        &self.runtime_config,
                        &decisions::ContextPackQuery {
                            topic,
                            entity_id: args.get("entity_id").and_then(Value::as_str),
                            domain: args.get("domain").and_then(Value::as_str),
                            lookback_days: args
                                .get("lookback_days")
                                .and_then(Value::as_u64)
                                .unwrap_or(14),
                            token_budget: args.get("token_budget").and_then(Value::as_i64),
                            include_decisions: args
                                .get("include_decisions")
                                .and_then(Value::as_bool)
                                .unwrap_or(true),
                            capture_queue_pending: provenance.capture_queue_pending,
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    serde_json::to_value(pack).map_err(|e| e.to_string())?
                }
                "ut_decision_recall" => {
                    let home_dir = self
                        .home
                        .as_deref()
                        .or_else(|| self.path.parent())
                        .ok_or("ut_decision_recall requires home directory")?;
                    let items = decisions::recall_decisions(
                        home_dir,
                        native_scope,
                        &self.policy,
                        &self.runtime_config,
                        &decisions::RecallQuery {
                            query: args.get("query").and_then(Value::as_str),
                            entity_id: args.get("entity_id").and_then(Value::as_str),
                            domain: args.get("domain").and_then(Value::as_str),
                            status: args.get("status").and_then(Value::as_str),
                            verdict: args.get("verdict").and_then(Value::as_str),
                            due_before: args.get("due_before").and_then(Value::as_str),
                            include_proposed: args
                                .get("include_proposed")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            limit: u32_arg(args, "limit", 10),
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    serde_json::to_value(items).map_err(|e| e.to_string())?
                }
                "ut_pending_replies" => {
                    let min_age_mins = args
                        .get("min_age_mins")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let limit = u32_arg(args, "limit", 20);
                    let lookback_days = args
                        .get("lookback_days")
                        .and_then(Value::as_u64)
                        .unwrap_or(30);
                    let include_groups = args
                        .get("include_groups")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let res = pending::pending_replies_with_policy(
                        pool,
                        native_scope,
                        &self.policy,
                        &pending::PendingRepliesQuery {
                            min_age_mins,
                            limit,
                            lookback_days,
                            include_groups,
                            ..Default::default()
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    serde_json::to_value(res).map_err(|e| e.to_string())?
                }
                _ => return Err(format!("unknown KB tool: {name}")),
            };
            if name == "kb_search"
                && let Some(reason) = &provenance.stale_reason
            {
                data["completeness"]["status"] = json!("partial");
                if let Some(reasons) = data["completeness"]["reasons"].as_array_mut() {
                    reasons.retain(|reason| reason != "no_match");
                    reasons.push(json!(reason));
                }
            }
            let mut envelope = json!({"provenance":provenance,"data":data});
            if let Some(rev) = revision {
                envelope["artifact"] = json!(rev);
            }
            Ok(envelope)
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

    /// The native `ut-kb.sqlite`, when this hub has one configured and readable.
    /// Callers that need native-only tables must use this instead of bypassing router health.
    pub fn readable_native_path(&self, scope: KbScope) -> Option<&Path> {
        self.native
            .as_ref()
            .filter(|native| native.status(scope).available)
            .map(|native| native.path())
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
                stale_reason: None,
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
            let expected = args
                .get("expected_version")
                .map(|v| v.as_str().ok_or("invalid expected_version"))
                .transpose()?;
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
                "kb_entity" | "kb_graph" | "kb_people" | "kb_recent" | "kb_timeline"
                | "kb_views" => Err(format!(
                    "{name} requires native ut-kb.sqlite (run `ut kb import` and `ut kb ontology --build`)"
                )),
                _ => Err(format!("unknown KB tool: {name}")),
            };
            if let (Some(version), Ok(value)) = (expected, &result)
                && matches!(name, "kb_read_chunk" | "kb_outline")
                && value["data"]["artifact"]["version"] != version
            {
                return Err("KB source version changed, repeat search".into());
            }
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

fn u32_arg(args: &Value, key: &str, default: u32) -> u32 {
    args.get(key)
        .and_then(Value::as_u64)
        .map_or(default, |v| u32::try_from(v).unwrap_or(u32::MAX))
}
