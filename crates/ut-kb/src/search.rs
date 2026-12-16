//! Governed search and hierarchical reads over the native store.

use crate::curation::{lifecycle_sql, noise_sql};
use crate::model::{AccessScope, Lifecycle};
use crate::policy::allows;
use crate::store::{ReadPool, StoreError};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

pub trait VectorReranker {
    fn rerank(&self, hits: &mut [SearchHit]) -> Result<(), SearchError>;
}

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("invalid query")]
    InvalidQuery,
    #[error("KB source version changed, repeat search")]
    VersionChanged,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchHit {
    pub chunk_id: i64,
    pub artifact_id: String,
    pub title: String,
    pub kind: String,
    pub domain: String,
    pub heading: String,
    pub snippet: String,
    pub score: f64,
    pub est_tokens: i64,
    pub version: String,
    pub updated_at: String,
    pub lifecycle: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Completeness {
    pub status: String,
    pub returned: usize,
    pub token_budget: i64,
    pub used_tokens: i64,
    pub reasons: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchResult {
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub completeness: Completeness,
}

pub fn cjk_tokens(input: &str) -> Vec<String> {
    let lower = input.to_lowercase();
    let mut out = Vec::new();
    let mut ascii = String::new();
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            ascii.push(ch);
        } else if !ascii.is_empty() {
            if ascii.len() >= 2 {
                out.push(std::mem::take(&mut ascii));
            } else {
                ascii.clear();
            }
        }
    }
    if !ascii.is_empty() && ascii.len() >= 2 {
        out.push(ascii);
    }
    let chars: Vec<char> = lower.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if (0x4e00..=0x9fff).contains(&(chars[i] as u32)) {
            let start = i;
            while i < chars.len() && (0x4e00..=0x9fff).contains(&(chars[i] as u32)) {
                i += 1;
            }
            if i - start == 1 {
                out.push(chars[start].to_string());
            } else {
                for j in start..i - 1 {
                    out.push(chars[j..j + 2].iter().collect());
                }
            }
        } else {
            i += 1;
        }
    }
    out.sort();
    out.dedup();

    out
}
pub fn estimate_tokens(text: &str) -> i64 {
    let cjk = text
        .chars()
        .filter(|c| (0x4e00..=0x9fff).contains(&(*c as u32)))
        .count();
    let ascii = text.chars().count().saturating_sub(cjk);
    (cjk * 72 + ascii * 28).div_ceil(100) as i64
}
fn match_expr(query: &str) -> String {
    cjk_tokens(query)
        .into_iter()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

pub fn search(
    pool: &ReadPool,
    scope: AccessScope,
    query: &str,
    domain: Option<&str>,
    limit: u32,
    token_budget: i64,
) -> Result<SearchResult, SearchError> {
    let expr = match_expr(query);
    if expr.is_empty() {
        return Ok(SearchResult {
            query: query.into(),
            hits: vec![],
            completeness: Completeness {
                status: "empty query".into(),
                returned: 0,
                token_budget,
                used_tokens: 0,
                reasons: vec!["empty_query".into()],
            },
        });
    }
    let conn = pool.connection()?;
    let mut sql = format!("SELECT c.id,c.artifact_id,a.title,a.kind,a.domain,c.heading,c.raw_text,c.est_tokens,bm25(chunks_fts),{},CAST(a.mtime AS TEXT)
        FROM chunks_fts JOIN chunks c ON c.id=chunks_fts.rowid JOIN artifacts a ON a.id=c.artifact_id
        WHERE chunks_fts MATCH ? AND {}",version_sql("a"),artifact_filter(scope,"a"));
    if domain.is_some() {
        sql.push_str(" AND a.domain=?");
    }
    sql.push_str(" ORDER BY bm25(chunks_fts),c.id LIMIT ?");
    let cap = i64::from(limit.clamp(1, 50));
    let mut stmt = conn.prepare(&sql)?;
    let mut hits = Vec::new();
    let mut rows = if let Some(d) = domain {
        stmt.query(params![expr, d, cap + 1])?
    } else {
        stmt.query(params![expr, cap + 1])?
    };
    let mut used_tokens = 0i64;
    let mut reasons = Vec::new();
    let mut examined = 0;
    while let Some(r) = rows.next()? {
        if examined == cap {
            reasons.push("limit".to_owned());
            break;
        }
        examined += 1;
        let text: String = r.get(6)?;
        let est = r.get::<_, i64>(7)?;
        let est = if est > 0 {
            est
        } else {
            estimate_tokens(&text).max(1)
        };
        if token_budget > 0 && est > token_budget - used_tokens {
            if !reasons.iter().any(|r| r == "token_budget") {
                reasons.push("token_budget".into());
            }
            continue;
        }
        used_tokens = used_tokens.saturating_add(est);
        hits.push(SearchHit {
            chunk_id: r.get(0)?,
            artifact_id: r.get(1)?,
            title: r.get(2)?,
            kind: r.get(3)?,
            domain: r.get(4)?,
            heading: r.get(5)?,
            snippet: text.chars().take(280).collect(),
            score: r.get::<_, f64>(8)?.abs(),
            est_tokens: est,
            version: r.get(9)?,
            updated_at: r.get(10)?,
            lifecycle: "canonical".into(),
        });
    }
    if hits.is_empty() && reasons.is_empty() {
        reasons.push("no_match".into());
    }
    let partial = reasons.iter().any(|r| r != "no_match");
    let n = hits.len();
    Ok(SearchResult {
        query: query.into(),
        hits,
        completeness: Completeness {
            status: if partial { "partial" } else { "complete" }.into(),
            returned: n,
            token_budget,
            used_tokens,
            reasons,
        },
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BrowseItem {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub lifecycle: String,
    pub mtime: i64,
    pub superseded_by: Option<String>,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Overview {
    pub entities: u64,
    pub artifacts: u64,
    pub chunks: u64,
    pub events: u64,
    pub claims: u64,
}

pub fn overview(pool: &ReadPool, scope: AccessScope) -> Result<Overview, SearchError> {
    let conn = pool.connection()?;
    let artifact_filter = artifact_filter(scope, "a");
    let entity_filter = entity_scope_sql(scope, "e");
    let event_filter = event_filter(scope, "ev", false);
    let claim_filter = claim_filter(scope, false);
    let entities = conn.query_row(
        &format!("SELECT count(*) FROM entities e WHERE {entity_filter}"),
        [],
        |r| r.get::<_, i64>(0),
    )?;
    let artifacts = conn.query_row(
        &format!("SELECT count(*) FROM artifacts a WHERE {artifact_filter}"),
        [],
        |r| r.get::<_, i64>(0),
    )?;
    let chunks = conn.query_row(
        &format!("SELECT count(*) FROM chunks c JOIN artifacts a ON a.id=c.artifact_id WHERE {artifact_filter}"),
        [],
        |r| r.get::<_, i64>(0),
    )?;
    let events = conn.query_row(
        &format!("SELECT count(*) FROM events ev WHERE {event_filter}"),
        [],
        |r| r.get::<_, i64>(0),
    )?;
    let claims = conn.query_row(
        &format!("SELECT count(*) FROM claims c WHERE {claim_filter}"),
        [],
        |r| r.get::<_, i64>(0),
    )?;
    Ok(Overview {
        entities: entities as u64,
        artifacts: artifacts as u64,
        chunks: chunks as u64,
        events: events as u64,
        claims: claims as u64,
    })
}

fn entity_scope_sql(scope: AccessScope, alias: &str) -> String {
    match scope {
        AccessScope::Owner => "1=1".into(),
        AccessScope::NonSensitive => format!("{alias}.domain != 'study:personal'"),
        AccessScope::WorkOnly => format!("{alias}.domain LIKE 'work:%'"),
    }
}

fn scope_sql(scope: AccessScope, alias: &str) -> String {
    match scope {
        AccessScope::Owner => "1=1".into(),
        AccessScope::NonSensitive => {
            format!("{alias}.sensitivity != 'private_self' AND {alias}.domain != 'study:personal'")
        }
        AccessScope::WorkOnly => {
            format!("{alias}.domain LIKE 'work:%' AND {alias}.sensitivity != 'private_self'")
        }
    }
}

pub fn version_sql(alias: &str) -> String {
    format!(
        "COALESCE(NULLIF({alias}.content_sha256,''),NULLIF({alias}.blob_sha256,''),'mtime:'||{alias}.mtime||':'||{alias}.version_label)"
    )
}

fn visible_sql(scope: AccessScope, alias: &str) -> String {
    format!("{} AND NOT {}", scope_sql(scope, alias), noise_sql(alias))
}

/// SQL aliases are constants at the call site. Apply before LIMIT to avoid losing eligible hits.
pub fn artifact_filter(scope: AccessScope, alias: &str) -> String {
    format!(
        "{} AND ({})='canonical'",
        visible_sql(scope, alias),
        lifecycle_sql(alias, false)
    )
}

fn evidence_filter(
    scope: AccessScope,
    alias: &str,
    source: &str,
    kind: &str,
    bundle: bool,
) -> String {
    let mut filter = scope_sql(scope, alias);
    let mut artifact = artifact_filter(scope, "a");
    if bundle {
        filter.push_str(&format!(" AND {alias}.sensitivity!='private_self'"));
        artifact.push_str(" AND a.sensitivity!='private_self' AND a.kind NOT IN ('feishu_mail','feishu_chat','feishu_dm')");
    }
    format!("{filter} AND NOT EXISTS(SELECT 1 FROM human_overrides h WHERE h.verdict='noise' AND h.target_key IN ('{kind}:'||{alias}.id,'{kind}:'||{alias}.{kind}_key))
      AND ({alias}.{source} IS NULL OR EXISTS(SELECT 1 FROM artifacts a WHERE a.id={alias}.{source} AND {artifact} AND {alias}.source_version={}))",version_sql("a"))
}

pub fn event_filter(scope: AccessScope, alias: &str, bundle: bool) -> String {
    evidence_filter(scope, alias, "artifact_id", "event", bundle)
}
fn claim_filter(scope: AccessScope, bundle: bool) -> String {
    format!(
        "c.status IN ('active','disputed') AND COALESCE(c.superseded_by,'')='' AND {}",
        evidence_filter(scope, "c", "source_artifact", "claim", bundle)
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Revision {
    pub lifecycle: String,
    pub superseded_by: Option<String>,
    pub version: String,
    pub historical: bool,
    pub version_label: String,
}

// A pin can change the winner before the next scan. Never expose an inaccessible successor ID.
fn successor_sql(scope: AccessScope) -> String {
    format!(
        "(SELECT replacement.id FROM artifacts replacement
        WHERE replacement.id<>a.id AND {} AND
          ((a.doc_family_id<>'' AND replacement.doc_family_id=a.doc_family_id)
           OR (a.doc_family_id='' AND replacement.id=a.superseded_by))
        ORDER BY replacement.mtime DESC,replacement.id DESC LIMIT 1)",
        artifact_filter(scope, "replacement")
    )
}

fn revision(
    conn: &rusqlite::Connection,
    scope: AccessScope,
    id: &str,
    expected: Option<&str>,
) -> Result<Option<Revision>, SearchError> {
    let row = conn
        .query_row(
            &format!(
                "SELECT {},{}, {},a.version_label FROM artifacts a WHERE a.id=? AND {}",
                lifecycle_sql("a", false),
                successor_sql(scope),
                version_sql("a"),
                visible_sql(scope, "a")
            ),
            [id],
            |r| {
                let lifecycle: String = r.get(0)?;
                Ok(Revision {
                    historical: lifecycle != "canonical",
                    lifecycle,
                    superseded_by: r.get(1)?,
                    version: r.get(2)?,
                    version_label: r.get(3)?,
                })
            },
        )
        .optional()?;
    if let Some(expected) = expected
        && row.as_ref().is_none_or(|rev| rev.version != expected)
    {
        return Err(SearchError::VersionChanged);
    }
    Ok(row)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Outline {
    pub artifact_id: String,
    pub title: String,
    pub kind: String,
    pub domain: String,
    pub uri: String,
    pub lifecycle: String,
    pub chunks: Vec<(i64, i64, String, i64, String)>,
    pub version: String,
    pub superseded_by: Option<String>,
    pub historical: bool,
    pub version_label: String,
}

pub fn outline(
    pool: &ReadPool,
    scope: AccessScope,
    artifact_id: &str,
) -> Result<Option<Outline>, SearchError> {
    outline_version(pool, scope, artifact_id, None)
}

pub fn outline_version(
    pool: &ReadPool,
    scope: AccessScope,
    artifact_id: &str,
    expected: Option<&str>,
) -> Result<Option<Outline>, SearchError> {
    let conn = pool.connection()?;
    let conn = conn.unchecked_transaction()?;
    let Some(rev) = revision(&conn, scope, artifact_id, expected)? else {
        return Ok(None);
    };
    let filter = visible_sql(scope, "a");
    let artifact = conn.query_row(
        &format!("SELECT a.id,a.title,a.kind,a.domain,a.uri,a.lifecycle FROM artifacts a WHERE a.id=? AND {filter}"),
        [artifact_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?)),
    ).optional()?;
    let Some((id, title, kind, domain, uri, _)) = artifact else {
        return Ok(None);
    };
    let mut stmt = conn.prepare("SELECT id,ordinal,heading,est_tokens,substr(raw_text,1,120) FROM chunks WHERE artifact_id=? ORDER BY ordinal")?;
    let chunks = stmt
        .query_map([artifact_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(Outline {
        artifact_id: id,
        title,
        kind,
        domain,
        uri,
        lifecycle: rev.lifecycle,
        version: rev.version,
        superseded_by: rev.superseded_by,
        historical: rev.historical,
        version_label: rev.version_label,
        chunks,
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClaimRow {
    pub id: i64,
    pub domain: String,
    pub entity_id: Option<String>,
    pub topic: String,
    pub text: String,
    pub status: String,
    pub doc_date: String,
    pub superseded_by: Option<String>,
    pub source_artifact: Option<String>,
    pub source_version: Option<String>,
}

pub fn claims(
    pool: &ReadPool,
    scope: AccessScope,
    entity_id: Option<&str>,
    artifact_id: Option<&str>,
    limit: u32,
) -> Result<Vec<ClaimRow>, SearchError> {
    let conn = pool.connection()?;
    let mut sql = format!(
        "SELECT c.id,c.domain,c.entity_id,c.topic,c.text,c.status,c.doc_date,c.superseded_by,c.source_artifact,c.source_version FROM claims c WHERE {}",
        claim_filter(scope, false)
    );
    if entity_id.is_some() {
        sql.push_str(" AND c.entity_id=?");
    }
    if artifact_id.is_some() {
        sql.push_str(" AND c.source_artifact=?");
    }
    sql.push_str(" ORDER BY CASE c.status WHEN 'active' THEN 0 WHEN 'disputed' THEN 1 ELSE 2 END,c.doc_date DESC LIMIT ?");
    let mut args: Vec<String> = Vec::new();
    if let Some(value) = entity_id {
        args.push(value.to_owned());
    }
    if let Some(value) = artifact_id {
        args.push(value.to_owned());
    }
    let cap = limit.clamp(1, 200) as i64;
    let mut stmt = conn.prepare(&sql)?;
    let mut params: Vec<&dyn rusqlite::ToSql> = args
        .iter()
        .map(|value| value as &dyn rusqlite::ToSql)
        .collect();
    params.push(&cap);
    let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(ClaimRow {
            id: r.get(0)?,
            domain: r.get(1)?,
            entity_id: r.get(2)?,
            topic: r.get(3)?,
            text: r.get(4)?,
            status: r.get(5)?,
            doc_date: r.get(6)?,
            superseded_by: r.get(7)?,
            source_artifact: r.get(8)?,
            source_version: r.get(9)?,
        });
    }
    Ok(out)
}
pub fn browse(
    pool: &ReadPool,
    scope: AccessScope,
    entity: Option<&str>,
    domain: Option<&str>,
    kind: Option<&str>,
    lifecycle: Option<Lifecycle>,
    limit: u32,
) -> Result<Vec<BrowseItem>, SearchError> {
    let conn = pool.connection()?;
    let mut sql = format!(
        "SELECT a.id,a.title,a.kind,a.domain,a.entity_id,{} AS effective,a.mtime,{},{} FROM artifacts a WHERE {} AND effective=?",
        lifecycle_sql("a", false),
        successor_sql(scope),
        version_sql("a"),
        visible_sql(scope, "a")
    );
    if entity.is_some() {
        sql.push_str(" AND a.entity_id=?");
    }
    if domain.is_some() {
        sql.push_str(" AND a.domain=?");
    }
    if kind.is_some() {
        sql.push_str(" AND a.kind=?");
    }
    sql.push_str(" ORDER BY a.mtime DESC,a.id LIMIT ?");
    let mut stmt = conn.prepare(&sql)?;
    let mut owned_args = vec![
        lifecycle
            .unwrap_or(Lifecycle::Canonical)
            .as_str()
            .to_owned(),
    ];
    if let Some(value) = entity {
        owned_args.push(value.to_owned());
    }
    if let Some(value) = domain {
        owned_args.push(value.to_owned());
    }
    if let Some(value) = kind {
        owned_args.push(value.to_owned());
    }
    let cap = limit.clamp(1, 100) as i64;
    let mut args: Vec<&dyn rusqlite::ToSql> = owned_args
        .iter()
        .map(|value| value as &dyn rusqlite::ToSql)
        .collect();
    args.push(&cap);
    let mut rows = stmt.query(rusqlite::params_from_iter(args))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(BrowseItem {
            id: r.get(0)?,
            title: r.get(1)?,
            kind: r.get(2)?,
            domain: r.get(3)?,
            entity_id: r.get(4)?,
            lifecycle: r.get(5)?,
            mtime: r.get(6)?,
            superseded_by: r.get(7)?,
            version: r.get(8)?,
        });
    }
    Ok(out)
}

pub fn read_chunk(
    pool: &ReadPool,
    scope: AccessScope,
    artifact_id: &str,
    chunk_id: Option<i64>,
) -> Result<Vec<(i64, String, String)>, SearchError> {
    let result = read_chunk_version(pool, scope, artifact_id, chunk_id, None)?;
    Ok(result
        .filter(|(rev, _)| !rev.historical)
        .map_or_else(Vec::new, |(_, chunks)| chunks))
}

pub type ChunkRead = (Revision, Vec<(i64, String, String)>);
pub fn read_chunk_version(
    pool: &ReadPool,
    scope: AccessScope,
    artifact_id: &str,
    chunk_id: Option<i64>,
    expected: Option<&str>,
) -> Result<Option<ChunkRead>, SearchError> {
    let c = pool.connection()?;
    let c = c.unchecked_transaction()?;
    let Some(rev) = revision(&c, scope, artifact_id, expected)? else {
        return Ok(None);
    };
    let mut sql="SELECT c.id,c.heading,c.raw_text FROM chunks c JOIN artifacts a ON a.id=c.artifact_id WHERE c.artifact_id=?".to_owned();
    sql.push_str(" AND ");
    sql.push_str(&scope_sql(scope, "a"));
    if chunk_id.is_some() {
        sql.push_str(" AND c.id=?");
    } else {
        sql.push_str(" ORDER BY c.ordinal LIMIT 2");
    }
    let mut s = c.prepare(&sql)?;
    let mut rows = if let Some(id) = chunk_id {
        s.query(params![artifact_id, id])?
    } else {
        s.query(params![artifact_id])?
    };
    let mut out = vec![];
    while let Some(r) = rows.next()? {
        out.push((r.get(0)?, r.get(1)?, r.get(2)?));
    }
    Ok(Some((rev, out)))
}

pub fn evidence_bundle(
    pool: &ReadPool,
    scope: AccessScope,
    entity_id: &str,
    max_docs: u32,
) -> Result<serde_json::Value, SearchError> {
    let c = pool.connection()?;
    let c = c.unchecked_transaction()?;
    let ent: Option<(String, String, String, String)> = c
        .query_row(
            &format!(
                "SELECT id,kind,domain,name FROM entities e WHERE id=? AND {}",
                entity_scope_sql(scope, "e")
            ),
            [entity_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((id, kind, domain, name)) = ent else {
        return Ok(serde_json::json!({"entity":null,"docs":[],"claims":[],"events":[]}));
    };
    if domain == "study:personal" || !allows(scope, &domain, crate::model::Sensitivity::Standard) {
        return Ok(serde_json::json!({"entity":null,"docs":[],"claims":[],"events":[]}));
    }
    let doc_filter = artifact_filter(scope, "a");
    let mut s = c.prepare(&format!("SELECT id,title,kind,domain,uri,{} FROM artifacts a WHERE entity_id=? AND sensitivity!='private_self' AND {} AND kind NOT IN ('feishu_mail','feishu_chat','feishu_dm') ORDER BY mtime DESC LIMIT ?",version_sql("a"), doc_filter))?;
    let docs = s.query_map(params![id,max_docs.clamp(1,50)], |r| Ok(serde_json::json!({"artifact_id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,"kind":r.get::<_,String>(2)?,"domain":r.get::<_,String>(3)?,"uri":r.get::<_,String>(4)?,"version":r.get::<_,String>(5)?,"lifecycle":"canonical"})))?.collect::<Result<Vec<_>,_>>()?;
    let mut claim_stmt = c.prepare(&format!("SELECT id,topic,text,status,doc_date,source_artifact,source_version FROM claims c WHERE entity_id=? AND {} ORDER BY doc_date DESC LIMIT 25", claim_filter(scope,true)))?;
    let claims = claim_stmt.query_map([entity_id], |r| Ok(serde_json::json!({"id":r.get::<_,i64>(0)?,"topic":r.get::<_,String>(1)?,"text":r.get::<_,String>(2)?,"status":r.get::<_,String>(3)?,"doc_date":r.get::<_,String>(4)?,"source_artifact":r.get::<_,Option<String>>(5)?,"source_version":r.get::<_,Option<String>>(6)?})))?.collect::<Result<Vec<_>,_>>()?;
    let mut event_stmt = c.prepare(&format!("SELECT id,kind,ts,summary,artifact_id,source_version FROM events ev WHERE entity_id=? AND {} ORDER BY ts DESC LIMIT 25", event_filter(scope,"ev",true)))?;
    let events = event_stmt.query_map([entity_id], |r| Ok(serde_json::json!({"id":r.get::<_,i64>(0)?,"kind":r.get::<_,String>(1)?,"ts":r.get::<_,String>(2)?,"summary":r.get::<_,String>(3)?,"artifact_id":r.get::<_,Option<String>>(4)?,"source_version":r.get::<_,Option<String>>(5)?})))?.collect::<Result<Vec<_>,_>>()?;
    Ok(
        serde_json::json!({"entity":{"id":id,"kind":kind,"domain":domain,"name":name},"docs":docs,"claims":claims,"events":events}),
    )
}
