//! Zero-dependency, strictly read-only static HTML browser for UnTread (`ut kb view`).
//!
//! Mental model (per @designer IA):
//!   "Read-only memory & ontology browser" — Overview (constellation + decisions queue + 14d
//!   timeline) -> Projects (UT-BENCH-v1 briefs + 4-swimlane ontology drilldown) -> Decisions
//!   (active + due revisit + conflicts) -> Recent & Artifacts (pending replies + timeline +
//!   recent artifacts + owner wechat digest). Staffing workload is kept as a secondary attribute
//!   strip on projects/people and an on-demand drawer, never hijacking the landing screen.
//!
//! Privacy boundary:
//! - Strictly OS read-only (`ReadPool` / `ut-decisions.sqlite`).
//! - Under `KbScope::WorkOnly`: NEVER loads `self/people.yaml`, excludes `private` decisions,
//!   does NOT copy `macro-constellation.html` or `wechat-digest.json`, and checks serialized
//!   payloads against `ScopePolicy::contains_sentinel`.
//! - Generated HTML files use mode `0600` on Unix.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use ut_kb::decisions::{RecallQuery, recall_decisions};
use ut_kb::model::AccessScope;
use ut_kb::ontology::people_directory_filtered_with_policy;
use ut_kb::pending::{PendingRepliesQuery, pending_replies_with_policy};
use ut_kb::policy::ScopePolicy;
use ut_kb::runtime_config::UtRuntimeConfig;
use ut_kb::search::{
    RecentQuery, TimelineQuery, overview_with_policy, recent_with_policy, timeline_with_policy,
};
use ut_kb::staffing::{
    PeopleDirectoryFilter, ProjectStaffingContext, StaffingStatusReport,
    list_project_staffing_contexts, staffing_status,
};
use ut_kb::store::ReadPool;

use super::KbScope;
use super::ontology_view::render_project_ontology_html;
use super::person_profiles::{load_owner_profiles, match_profile};

pub struct KbViewOptions<'a> {
    pub home: Option<&'a Path>,
    pub kb_db: &'a Path,
    pub out_dir: &'a Path,
    pub scope: KbScope,
    pub policy: &'a ScopePolicy,
    pub runtime_config: &'a UtRuntimeConfig,
    pub max_project_pages: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct KbViewReport {
    pub out_dir: String,
    pub index_html: String,
    pub scope: String,
    pub people_count: usize,
    pub projects_count: usize,
    pub project_pages_rendered: usize,
    pub decisions_count: usize,
    pub has_macro_constellation: bool,
}

#[derive(Debug, Clone, Serialize)]
struct ProjectRowView {
    name: String,
    slug: String,
    entity_id: Option<String>,
    code: Option<String>,
    status_level: String,
    status_label: String,
    stage: String,
    one_liner: String,
    bench_score: Option<f64>,
    bench_grade: Option<String>,
    blockers: Vec<Value>,
    deadlines: Vec<Value>,
    decisions_needed: Vec<Value>,
    highlights: Vec<Value>,
    key_people: Vec<Value>,
    doc_count: usize,
    owner: Option<String>,
    architect: Option<String>,
    backup: Option<String>,
    now_people: usize,
    now_confirmed_fte: f64,
    now_pending_fte: f64,
    now_total_fte: f64,
    ahead_confirmed_pw: f64,
    ahead_pending_pw: f64,
    members_this_week: Vec<Value>,
    alerts: Vec<Value>,
    ontology_href: Option<String>,
    summary: String,
}

#[derive(Debug, Clone, Serialize)]
struct HealthMetrics {
    total_relations: usize,
    total_people_entities: usize,
    placeholder_people_entities: usize,
    mapped_staffing_projects: usize,
    total_staffing_projects: usize,
}

struct WorkProjectMeta {
    name: String,
    summary: String,
    aliases: Vec<String>,
    doc_count: usize,
}

fn scope_to_access(scope: KbScope) -> AccessScope {
    match scope {
        KbScope::Owner => AccessScope::Owner,
        KbScope::NonSensitive => AccessScope::NonSensitive,
        KbScope::WorkOnly => AccessScope::WorkOnly,
    }
}

fn safe_slug(raw: &str) -> String {
    let stripped = raw
        .strip_prefix("ent:proj:")
        .or_else(|| raw.strip_prefix("proj_"))
        .unwrap_or(raw);
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in stripped.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (0x4E00..=0x9FFF).contains(&(ch as u32)) {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let clean = out.trim_matches('-').to_owned();
    if clean.is_empty() {
        "project".into()
    } else {
        clean
    }
}

fn write_private_html(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    std::fs::write(path, content).map_err(|e| format!("writing {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn escape_json_for_script_tag(val: &Value) -> String {
    let raw = serde_json::to_string(val).unwrap_or_else(|_| "{}".into());
    raw.replace("</", "<\\/")
        .replace("<!--", "<\\!--")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn inject_back_banner(html: &str, back_href: &str) -> String {
    let banner = format!(
        r#"<div style="position:sticky;top:0;z-index:999;display:flex;justify-content:space-between;align-items:center;padding:8px 18px;background:var(--surface,#ffffff);border-bottom:1px solid var(--border,rgba(24,24,27,.10));font-size:12px;"><a href="{back_href}" style="color:var(--c-org,#1d4ed8);font-weight:600;text-decoration:none;">← 返回 UnTread 全景总览</a><span style="color:var(--muted,#71717a);">项目四泳道本体 · 只读视图</span></div>"#
    );
    if let Some(pos) = html.find("<body>") {
        let mut out = String::with_capacity(html.len() + banner.len());
        out.push_str(&html[..pos + 6]);
        out.push_str(&banner);
        out.push_str(&html[pos + 6..]);
        out
    } else {
        format!("{banner}\n{html}")
    }
}

fn query_health_metrics(pool: &ReadPool) -> HealthMetrics {
    let Ok(conn) = pool.connection() else {
        return HealthMetrics {
            total_relations: 0,
            total_people_entities: 0,
            placeholder_people_entities: 0,
            mapped_staffing_projects: 0,
            total_staffing_projects: 0,
        };
    };
    let total_relations: i64 = conn
        .query_row("SELECT count(*) FROM relations", [], |r| r.get(0))
        .unwrap_or(0);
    let (total_people, placeholder_people): (i64, i64) = conn
        .query_row(
            "SELECT count(*),
                    COALESCE(sum(CASE WHEN summary='' OR summary LIKE '协作者（%' OR summary LIKE '协作者(%' THEN 1 ELSE 0 END), 0)
             FROM entities WHERE kind='person' AND domain LIKE 'work%'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or((0, 0));
    let (total_sp, mapped_sp): (i64, i64) = conn
        .query_row(
            "SELECT count(*),
                    COALESCE(sum(CASE WHEN project_entity_id != '' THEN 1 ELSE 0 END), 0)
             FROM work_staffing_projects
             WHERE run_id = (SELECT MAX(id) FROM work_staffing_runs WHERE status='ok')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or((0, 0));
    HealthMetrics {
        total_relations: total_relations.max(0) as usize,
        total_people_entities: total_people.max(0) as usize,
        placeholder_people_entities: placeholder_people.max(0) as usize,
        mapped_staffing_projects: mapped_sp.max(0) as usize,
        total_staffing_projects: total_sp.max(0) as usize,
    }
}

fn load_work_project_entities(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
) -> HashMap<String, WorkProjectMeta> {
    let mut map = HashMap::new();
    let Ok(conn) = pool.connection() else {
        return map;
    };
    let ent_f = policy.sql_filter(scope, ut_kb::ScopeTable::Entities, "e");
    let sql = format!(
        "SELECT e.id, e.name, e.summary, e.aliases_json,
                (SELECT count(*) FROM artifacts a WHERE a.entity_id = e.id AND a.lifecycle='canonical') AS doc_cnt
         FROM entities e
         WHERE e.kind='project' AND {}
         ORDER BY doc_cnt DESC, e.name ASC",
        ent_f.sql
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return map;
    };
    let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(ent_f.params), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
        ))
    }) else {
        return map;
    };
    for row in rows.flatten() {
        let aliases: Vec<String> = serde_json::from_str(&row.3).unwrap_or_default();
        map.insert(
            row.0,
            WorkProjectMeta {
                name: row.1,
                summary: row.2,
                aliases,
                doc_count: row.4.max(0) as usize,
            },
        );
    }
    map
}

/// Loads synthesized per-project brief JSON files from `$UT_HOME/briefs/*.json`
/// (excluding `macro-graph.json` and `wechat-digest.json`).
fn load_project_briefs(
    home: Option<&Path>,
    scope: KbScope,
    policy: &ScopePolicy,
) -> HashMap<String, Value> {
    let mut by_entity: HashMap<String, Value> = HashMap::new();
    let Some(h) = home else {
        return by_entity;
    };
    let dir = h.join("briefs");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return by_entity;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if matches!(fname, "macro-graph.json" | "wechat-digest.json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        if scope == KbScope::WorkOnly && policy.contains_sentinel(&raw) {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(eid) = val.get("entityId").and_then(Value::as_str)
            && !eid.trim().is_empty()
        {
            if scope == KbScope::WorkOnly
                && (eid.contains("personal") || policy.contains_sentinel(eid))
            {
                continue;
            }
            by_entity.insert(eid.to_owned(), val);
        }
    }
    by_entity
}

fn load_owner_wechat_digest(home: Option<&Path>, scope: KbScope) -> Option<Value> {
    if scope != KbScope::Owner {
        return None;
    }
    let path = home?.join("briefs").join("wechat-digest.json");
    let raw = std::fs::read_to_string(path).ok()?;
    let v = serde_json::from_str::<Value>(&raw).ok()?;
    // Keep only compact distilled sections (never dump raw full articles).
    Some(json!({
        "generatedAt": v.get("generatedAt"),
        "lookbackDays": v.get("lookbackDays"),
        "filteredAdArticles": v.get("filteredAdArticles"),
        "kennyWatch": v.get("kennyWatch").and_then(Value::as_array).map(|a| a.iter().take(6).cloned().collect::<Vec<_>>()).unwrap_or_default(),
        "workGroups": v.get("workGroups").and_then(Value::as_array).map(|a| a.iter().take(8).cloned().collect::<Vec<_>>()).unwrap_or_default(),
        "intelDigest": v.get("intelDigest").and_then(Value::as_array).map(|a| a.iter().take(8).cloned().collect::<Vec<_>>()).unwrap_or_default(),
    }))
}

/// Renders a single project's 4-swimlane ontology HTML directly using `ontology_view`.
pub fn render_single_project_view(
    home: Option<&Path>,
    kb_db: &Path,
    project_query: &str,
    scope: KbScope,
    policy: &ScopePolicy,
) -> Result<(String, String), String> {
    let pool = ReadPool::open(kb_db).map_err(|e| format!("opening KB: {e}"))?;
    let access = scope_to_access(scope);
    let projects = load_work_project_entities(&pool, access, policy);
    let q_low = project_query.trim().to_lowercase();
    let matched = projects.iter().find(|(id, meta)| {
        id.to_lowercase() == q_low
            || id
                .strip_prefix("ent:proj:")
                .is_some_and(|s| s.to_lowercase() == q_low)
            || meta.name.to_lowercase() == q_low
            || meta.aliases.iter().any(|a| a.to_lowercase() == q_low)
    });

    let (proj_id, proj_name, proj_summary, aliases) = if let Some((id, meta)) = matched {
        (
            id.strip_prefix("ent:proj:").unwrap_or(id).to_owned(),
            meta.name.clone(),
            if meta.summary.trim().is_empty() {
                None
            } else {
                Some(meta.summary.clone())
            },
            meta.aliases.clone(),
        )
    } else {
        (
            project_query.trim().to_owned(),
            project_query.trim().to_owned(),
            None,
            Vec::new(),
        )
    };

    let owner_home = if scope == KbScope::Owner { home } else { None };
    let html = render_project_ontology_html(
        owner_home,
        kb_db,
        &proj_id,
        &proj_name,
        proj_summary.as_deref(),
        &aliases,
    )?;
    if scope == KbScope::WorkOnly && policy.contains_sentinel(&html) {
        return Err("rendered project view blocked by work_only sentinel policy".into());
    }
    Ok((safe_slug(&proj_id), html))
}

fn status_rank(level: &str) -> u8 {
    match level {
        "red" => 0,
        "amber" => 1,
        "green" => 2,
        _ => 3,
    }
}

/// Generates the complete read-only static HTML browser (`index.html` + per-project ontology pages).
pub fn generate_kb_views(opts: &KbViewOptions<'_>) -> Result<KbViewReport, String> {
    let pool = ReadPool::open(opts.kb_db).map_err(|e| format!("opening KB: {e}"))?;
    let access = scope_to_access(opts.scope);

    // 1. KB overview + health + staffing summary (attribute layer).
    let overview = overview_with_policy(&pool, access, opts.policy)
        .map_err(|e| format!("kb overview: {e}"))?;
    let st_status: StaffingStatusReport =
        staffing_status(&pool, None).map_err(|e| format!("staffing status: {e}"))?;
    let health = query_health_metrics(&pool);

    // 2. Recent timeline (14d / top 50) + recent artifacts (top 80) + pending replies (top 20).
    let timeline_res = timeline_with_policy(
        &pool,
        access,
        opts.policy,
        &TimelineQuery {
            limit: 50,
            ..Default::default()
        },
    )
    .map_err(|e| format!("kb timeline: {e}"))?;
    let mut timeline_json: Vec<Value> = Vec::new();
    for ev in timeline_res.items {
        let v = serde_json::to_value(&ev).map_err(|e| e.to_string())?;
        if opts.scope == KbScope::WorkOnly && opts.policy.contains_sentinel(&v.to_string()) {
            continue;
        }
        timeline_json.push(v);
    }

    let recent_items = recent_with_policy(
        &pool,
        access,
        opts.policy,
        &RecentQuery {
            days: 14,
            limit: 80,
            ..Default::default()
        },
    )
    .map_err(|e| format!("kb recent: {e}"))?;
    let mut recent_json: Vec<Value> = Vec::new();
    for item in recent_items {
        let v = serde_json::to_value(&item).map_err(|e| e.to_string())?;
        if opts.scope == KbScope::WorkOnly && opts.policy.contains_sentinel(&v.to_string()) {
            continue;
        }
        recent_json.push(v);
    }

    let pending_items: Vec<Value> = match pending_replies_with_policy(
        &pool,
        access,
        opts.policy,
        &PendingRepliesQuery {
            limit: 20,
            lookback_days: 14,
            ..Default::default()
        },
    ) {
        Ok(res) => res
            .items
            .into_iter()
            .filter_map(|i| serde_json::to_value(&i).ok())
            .filter(|v| {
                opts.scope != KbScope::WorkOnly || !opts.policy.contains_sentinel(&v.to_string())
            })
            .collect(),
        Err(_) => Vec::new(),
    };

    // 3. People directory (knowledge entities + optional staffing attribute layer).
    let people_raw = people_directory_filtered_with_policy(
        &pool,
        access,
        opts.policy,
        &PeopleDirectoryFilter {
            limit: 100,
            ..Default::default()
        },
    )
    .map_err(|e| format!("kb people: {e}"))?;

    let owner_profiles = if opts.scope == KbScope::Owner {
        opts.home.map(load_owner_profiles).unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut people_json: Vec<Value> = Vec::with_capacity(people_raw.len());
    for p in &people_raw {
        let mut item = serde_json::to_value(p).map_err(|e| e.to_string())?;
        if opts.scope == KbScope::Owner
            && !owner_profiles.is_empty()
            && let Some(prof) = match_profile(&owner_profiles, &p.id, &p.name, &p.aliases)
            && let Some(obj) = item.as_object_mut()
        {
            obj.insert(
                "private_profile".into(),
                serde_json::to_value(prof).map_err(|e| e.to_string())?,
            );
        }
        if opts.scope == KbScope::WorkOnly && opts.policy.contains_sentinel(&item.to_string()) {
            continue;
        }
        people_json.push(item);
    }

    // 4. Projects: fuse UT-BENCH-v1 briefs/*.json + work entities + staffing attributes, then
    //    render per-project 4-swimlane ontology pages (prioritizing briefed & active projects).
    let briefs_by_eid = load_project_briefs(opts.home, opts.scope, opts.policy);
    let work_entities = load_work_project_entities(&pool, access, opts.policy);
    let staffing_list: Vec<ProjectStaffingContext> =
        list_project_staffing_contexts(&pool, None).map_err(|e| format!("staffing projects: {e}"))?;

    let mut staffing_by_eid: HashMap<String, ProjectStaffingContext> = HashMap::new();
    let mut unmapped_staffing: Vec<ProjectStaffingContext> = Vec::new();
    for sp in staffing_list {
        if let Some(ref eid) = sp.project_entity_id {
            staffing_by_eid.entry(eid.clone()).or_insert(sp);
        } else {
            unmapped_staffing.push(sp);
        }
    }

    // Build unified project candidate list: briefed entities first, then staffed/doc-rich entities.
    let mut ordered_eids: Vec<String> = Vec::new();
    let mut seen_eids: HashSet<String> = HashSet::new();
    let mut brief_eids: Vec<String> = briefs_by_eid.keys().cloned().collect();
    brief_eids.sort_by(|a, b| {
        let la = briefs_by_eid[a]
            .get("statusLevel")
            .and_then(Value::as_str)
            .unwrap_or("gray");
        let lb = briefs_by_eid[b]
            .get("statusLevel")
            .and_then(Value::as_str)
            .unwrap_or("gray");
        status_rank(la).cmp(&status_rank(lb)).then_with(|| a.cmp(b))
    });
    for eid in brief_eids {
        if seen_eids.insert(eid.clone()) {
            ordered_eids.push(eid);
        }
    }
    let mut remaining: Vec<(String, usize, f64)> = work_entities
        .iter()
        .filter(|(eid, _)| !seen_eids.contains(*eid))
        .map(|(eid, meta)| {
            let fte = staffing_by_eid
                .get(eid)
                .map_or(0.0, |s| s.now_total_fte);
            (eid.clone(), meta.doc_count, fte)
        })
        .collect();
    remaining.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| {
                b.2.partial_cmp(&a.2)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.0.cmp(&b.0))
    });
    for (eid, docs, fte) in remaining {
        if docs == 0 && fte <= 0.0 && ordered_eids.len() >= 60 {
            break;
        }
        if seen_eids.insert(eid.clone()) {
            ordered_eids.push(eid);
        }
    }

    let owner_home = if opts.scope == KbScope::Owner {
        opts.home
    } else {
        None
    };
    let projects_dir = opts.out_dir.join("projects");
    let mut rendered_pages = 0usize;
    let mut used_slugs: HashSet<String> = HashSet::new();
    let mut project_rows: Vec<ProjectRowView> = Vec::new();

    for eid in ordered_eids {
        let brief = briefs_by_eid.get(&eid);
        let meta = work_entities.get(&eid);
        let sp = staffing_by_eid.remove(&eid);

        let name = brief
            .and_then(|b| b.get("projectName").and_then(Value::as_str))
            .map(str::to_owned)
            .or_else(|| meta.map(|m| m.name.clone()))
            .or_else(|| sp.as_ref().map(|s| s.project_name.clone()))
            .unwrap_or_else(|| eid.clone());
        let summary = meta.map(|m| m.summary.clone()).unwrap_or_default();
        let aliases = meta.map(|m| m.aliases.clone()).unwrap_or_default();
        let doc_count = meta.map(|m| m.doc_count).unwrap_or(0);
        let slug_src = brief
            .and_then(|b| b.get("slug").and_then(Value::as_str))
            .map(str::to_owned)
            .unwrap_or_else(|| {
                eid.strip_prefix("ent:proj:")
                    .unwrap_or(&name)
                    .to_owned()
            });
        let mut slug = safe_slug(&slug_src);
        if used_slugs.contains(&slug) {
            let mut idx = 2usize;
            while used_slugs.contains(&format!("{slug}-{idx}")) {
                idx += 1;
            }
            slug = format!("{slug}-{idx}");
        }
        used_slugs.insert(slug.clone());

        let mut ontology_href = None;
        if rendered_pages < opts.max_project_pages
            && let Ok(raw_html) = render_project_ontology_html(
                owner_home,
                opts.kb_db,
                &slug_src,
                &name,
                if summary.is_empty() {
                    None
                } else {
                    Some(summary.as_str())
                },
                &aliases,
            )
            && (opts.scope != KbScope::WorkOnly || !opts.policy.contains_sentinel(&raw_html))
        {
            let page_html = inject_back_banner(&raw_html, "../index.html");
            write_private_html(&projects_dir.join(format!("{slug}.html")), &page_html)?;
            ontology_href = Some(format!("projects/{slug}.html"));
            rendered_pages += 1;
        }

        let status_level = brief
            .and_then(|b| b.get("statusLevel").and_then(Value::as_str))
            .unwrap_or("none")
            .to_owned();
        let status_label = brief
            .and_then(|b| b.get("statusLabel").and_then(Value::as_str))
            .unwrap_or("")
            .to_owned();
        let stage = brief
            .and_then(|b| b.get("stage").and_then(Value::as_str))
            .unwrap_or("")
            .to_owned();
        let one_liner = brief
            .and_then(|b| b.get("oneLiner").and_then(Value::as_str))
            .unwrap_or("")
            .to_owned();
        let bench_score = brief
            .and_then(|b| b.get("benchmark"))
            .and_then(|bm| bm.get("score"))
            .and_then(Value::as_f64);
        let bench_grade = brief
            .and_then(|b| b.get("benchmark"))
            .and_then(|bm| bm.get("grade"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let blockers = brief
            .and_then(|b| b.get("blockers").and_then(Value::as_array))
            .map(|a| a.iter().take(4).cloned().collect())
            .unwrap_or_default();
        let deadlines = brief
            .and_then(|b| b.get("deadlines").and_then(Value::as_array))
            .map(|a| a.iter().take(4).cloned().collect())
            .unwrap_or_default();
        let decisions_needed = brief
            .and_then(|b| b.get("decisionsNeeded").and_then(Value::as_array))
            .map(|a| a.iter().take(4).cloned().collect())
            .unwrap_or_default();
        let highlights = brief
            .and_then(|b| b.get("highlights").and_then(Value::as_array))
            .map(|a| a.iter().take(4).cloned().collect())
            .unwrap_or_default();
        let key_people = brief
            .and_then(|b| b.get("keyPeople").and_then(Value::as_array))
            .map(|a| a.iter().take(6).cloned().collect())
            .unwrap_or_default();

        let row = ProjectRowView {
            name,
            slug,
            entity_id: Some(eid),
            code: sp.as_ref().and_then(|s| s.project_code.clone()),
            status_level,
            status_label,
            stage,
            one_liner,
            bench_score,
            bench_grade,
            blockers,
            deadlines,
            decisions_needed,
            highlights,
            key_people,
            doc_count,
            owner: sp.as_ref().and_then(|s| s.owner.clone()),
            architect: sp.as_ref().and_then(|s| s.architect.clone()),
            backup: sp.as_ref().and_then(|s| s.backup.clone()),
            now_people: sp.as_ref().map_or(0, |s| s.now_people),
            now_confirmed_fte: sp.as_ref().map_or(0.0, |s| s.now_confirmed_fte),
            now_pending_fte: sp.as_ref().map_or(0.0, |s| s.now_pending_fte),
            now_total_fte: sp.as_ref().map_or(0.0, |s| s.now_total_fte),
            ahead_confirmed_pw: sp.as_ref().map_or(0.0, |s| s.ahead_confirmed_pw),
            ahead_pending_pw: sp.as_ref().map_or(0.0, |s| s.ahead_pending_pw),
            members_this_week: sp
                .as_ref()
                .map(|s| {
                    s.members_this_week
                        .iter()
                        .filter_map(|m| serde_json::to_value(m).ok())
                        .collect()
                })
                .unwrap_or_default(),
            alerts: sp
                .as_ref()
                .map(|s| {
                    s.alerts
                        .iter()
                        .filter_map(|a| serde_json::to_value(a).ok())
                        .collect()
                })
                .unwrap_or_default(),
            ontology_href,
            summary,
        };
        if opts.scope == KbScope::WorkOnly
            && opts
                .policy
                .contains_sentinel(&serde_json::to_string(&row).unwrap_or_default())
        {
            continue;
        }
        project_rows.push(row);
    }

    // Append active unmapped staffing-only projects at the tail so no staffing project is lost.
    for sp in unmapped_staffing {
        if sp.now_total_fte <= 0.0 && sp.ahead_confirmed_pw <= 0.0 {
            continue;
        }
        let slug = safe_slug(&sp.project_name);
        let row = ProjectRowView {
            name: sp.project_name,
            slug,
            entity_id: None,
            code: sp.project_code,
            status_level: "none".into(),
            status_label: String::new(),
            stage: String::new(),
            one_liner: String::new(),
            bench_score: None,
            bench_grade: None,
            blockers: Vec::new(),
            deadlines: Vec::new(),
            decisions_needed: Vec::new(),
            highlights: Vec::new(),
            key_people: Vec::new(),
            doc_count: 0,
            owner: sp.owner,
            architect: sp.architect,
            backup: sp.backup,
            now_people: sp.now_people,
            now_confirmed_fte: sp.now_confirmed_fte,
            now_pending_fte: sp.now_pending_fte,
            now_total_fte: sp.now_total_fte,
            ahead_confirmed_pw: sp.ahead_confirmed_pw,
            ahead_pending_pw: sp.ahead_pending_pw,
            members_this_week: sp
                .members_this_week
                .into_iter()
                .filter_map(|m| serde_json::to_value(m).ok())
                .collect(),
            alerts: sp
                .alerts
                .into_iter()
                .filter_map(|a| serde_json::to_value(a).ok())
                .collect(),
            ontology_href: None,
            summary: String::new(),
        };
        if opts.scope == KbScope::WorkOnly
            && opts
                .policy
                .contains_sentinel(&serde_json::to_string(&row).unwrap_or_default())
        {
            continue;
        }
        project_rows.push(row);
    }

    // 5. Decisions (open + proposed under Owner; WorkOnly strictly filtered).
    let mut decisions_json: Vec<Value> = Vec::new();
    if let Some(h) = opts.home
        && let Ok(list) = recall_decisions(
            h,
            access,
            opts.policy,
            opts.runtime_config,
            &RecallQuery {
                query: None,
                entity_id: None,
                domain: None,
                status: None,
                verdict: None,
                due_before: None,
                include_proposed: opts.scope == KbScope::Owner,
                limit: 100,
            },
        )
    {
        for item in list {
            let val = serde_json::to_value(&item).map_err(|e| e.to_string())?;
            if opts.scope == KbScope::WorkOnly && opts.policy.contains_sentinel(&val.to_string()) {
                continue;
            }
            decisions_json.push(val);
        }
    }

    // 6. Optional Owner-only macro constellation & wechat digest.
    let mut has_macro_constellation = false;
    if opts.scope == KbScope::Owner
        && let Some(h) = opts.home
    {
        let macro_src = h.join("briefs").join("macro-constellation.html");
        if macro_src.is_file()
            && let Ok(macro_html) = std::fs::read_to_string(&macro_src)
        {
            // Support `?embed=1` mode when embedded inside index.html so the SVG constellation
            // fills 100% of the left canvas without duplicate topbars or stacked inspector panels.
            let embed_patch = r#"<script>(function(){if(new URLSearchParams(location.search).get('embed')==='1'){var s=document.createElement('style');s.textContent='.page{padding:0!important;gap:0!important;max-width:none!important}.topbar,.inspector{display:none!important}.workspace{grid-template-columns:1fr!important}.canvas-card{border:0!important;border-radius:0!important;box-shadow:none!important}';document.head.appendChild(s);}})();</script></body>"#;
            let patched = if macro_html.contains("</body>") {
                macro_html.replacen("</body>", embed_patch, 1)
            } else {
                macro_html
            };
            write_private_html(&opts.out_dir.join("macro-constellation.html"), &patched)?;
            has_macro_constellation = true;
        }
    }
    let wechat_digest = load_owner_wechat_digest(opts.home, opts.scope);

    let weeks_header: Vec<String> = people_raw
        .iter()
        .find_map(|p| p.staffing.as_ref())
        .map(|s| s.weeks.iter().map(|w| w.week.clone()).collect())
        .unwrap_or_default();

    let generated_at = {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let dt = ut_kb::staffing::SimpleDate::from_days((secs + 8 * 3600).div_euclid(86_400));
        let rem = (secs + 8 * 3600).rem_euclid(86_400);
        format!(
            "{} {:02}:{:02} UTC+8",
            dt.format(),
            rem / 3600,
            (rem % 3600) / 60
        )
    };
    let today_iso = ut_kb::staffing::today_utc_date().format();

    let data_payload = json!({
        "generated_at": generated_at,
        "today": today_iso,
        "scope": opts.scope.as_str(),
        "overview": {
            "artifacts": overview.artifacts,
            "chunks": overview.chunks,
            "entities": overview.entities,
            "relations": health.total_relations,
            "events": overview.events,
            "claims": overview.claims,
        },
        "health": health,
        "staffing_status": st_status,
        "weeks": weeks_header,
        "people": people_json,
        "projects": project_rows,
        "decisions": decisions_json,
        "timeline": timeline_json,
        "recent": recent_json,
        "pending": pending_items,
        "wechat_digest": wechat_digest,
        "has_macro_constellation": has_macro_constellation,
    });

    let index_html = render_index_html(&data_payload);
    if opts.scope == KbScope::WorkOnly && opts.policy.contains_sentinel(&index_html) {
        return Err("rendered index.html blocked by work_only sentinel policy".into());
    }
    let index_path = opts.out_dir.join("index.html");
    write_private_html(&index_path, &index_html)?;

    Ok(KbViewReport {
        out_dir: opts.out_dir.display().to_string(),
        index_html: index_path.display().to_string(),
        scope: opts.scope.as_str().to_owned(),
        people_count: people_json.len(),
        projects_count: project_rows.len(),
        project_pages_rendered: rendered_pages,
        decisions_count: decisions_json.len(),
        has_macro_constellation,
    })
}

fn render_index_html(payload: &Value) -> String {
    let embedded = escape_json_for_script_tag(payload);
    INDEX_TEMPLATE.replace("__UT_DATA_JSON__", &embedded)
}

const INDEX_TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<meta name="color-scheme" content="light dark" />
<title>UnTread · 只读记忆与本体浏览器</title>
<style>
  /* Shared design tokens aligned with macro-constellation.html (warm paper / deep charcoal) */
  :root {
    --bg: #f4f4f2;
    --surface: #ffffff;
    --shell: #f9f9f7;
    --well: #efefe9;
    --border: rgba(24, 24, 27, 0.09);
    --border-strong: rgba(24, 24, 27, 0.18);
    --text: #18181b;
    --text-2: #52525b;
    --text-3: #71717a;
    --accent: #1d4ed8;
    --red: #dc2626;
    --amber: #d97706;
    --green: #16a34a;
    --bg-red: rgba(220, 38, 38, 0.09);
    --bg-amber: rgba(217, 119, 6, 0.10);
    --bg-green: rgba(22, 163, 74, 0.10);
    --bg-accent: rgba(29, 78, 216, 0.09);
    --shadow-card: 0 1px 2px rgba(0,0,0,0.04), 0 6px 18px rgba(0,0,0,0.035);
  }
  @media (prefers-color-scheme: dark) {
    :root:not([data-theme="light"]) {
      --bg: #0c0d10;
      --surface: #181b21;
      --shell: #13151a;
      --well: #0f1116;
      --border: rgba(255, 255, 255, 0.08);
      --border-strong: rgba(255, 255, 255, 0.18);
      --text: #f4f4f5;
      --text-2: #a1a1aa;
      --text-3: #71717a;
      --accent: #6ea8fe;
      --red: #f87171;
      --amber: #fbbf24;
      --green: #4ade80;
      --bg-red: rgba(248, 113, 113, 0.14);
      --bg-amber: rgba(251, 191, 36, 0.14);
      --bg-green: rgba(74, 222, 128, 0.13);
      --bg-accent: rgba(110, 168, 254, 0.14);
      --shadow-card: 0 1px 2px rgba(0,0,0,0.35), 0 8px 24px rgba(0,0,0,0.30);
    }
  }
  :root[data-theme="dark"] {
    --bg: #0c0d10; --surface: #181b21; --shell: #13151a; --well: #0f1116;
    --border: rgba(255, 255, 255, 0.08); --border-strong: rgba(255, 255, 255, 0.18);
    --text: #f4f4f5; --text-2: #a1a1aa; --text-3: #71717a;
    --accent: #6ea8fe; --red: #f87171; --amber: #fbbf24; --green: #4ade80;
    --bg-red: rgba(248, 113, 113, 0.14); --bg-amber: rgba(251, 191, 36, 0.14);
    --bg-green: rgba(74, 222, 128, 0.13); --bg-accent: rgba(110, 168, 254, 0.14);
    --shadow-card: 0 1px 2px rgba(0,0,0,0.35), 0 8px 24px rgba(0,0,0,0.30);
  }
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    background: var(--bg);
    color: var(--text);
    font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Helvetica Neue", sans-serif;
    font-size: 13px;
    line-height: 1.5;
    -webkit-font-smoothing: antialiased;
  }
  .page {
    max-width: 1640px;
    margin: 0 auto;
    padding: 12px 18px 28px;
    display: flex;
    flex-direction: column;
    gap: 12px;
    min-height: 100vh;
  }
  .topbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 14px;
    padding: 9px 14px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 14px;
    box-shadow: var(--shadow-card);
    flex-wrap: wrap;
  }
  .brand { display: flex; align-items: baseline; gap: 10px; flex-wrap: wrap; }
  .brand-title { font-size: 15px; font-weight: 700; letter-spacing: -0.01em; }
  .brand-meta { font-size: 12px; color: var(--text-3); font-variant-numeric: tabular-nums; }
  .seg {
    display: inline-flex;
    padding: 3px;
    border-radius: 10px;
    background: var(--well);
    border: 1px solid var(--border);
    gap: 2px;
  }
  .seg button {
    appearance: none;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-2);
    font: inherit;
    font-size: 12.5px;
    font-weight: 560;
    padding: 5px 12px;
    border-radius: 7px;
    cursor: pointer;
    white-space: nowrap;
  }
  .seg button.active {
    background: var(--surface);
    color: var(--text);
    border-color: var(--border);
    box-shadow: 0 1px 2px rgba(0,0,0,0.06);
  }
  .seg .cnt { font-size: 11px; color: var(--text-3); margin-left: 4px; font-variant-numeric: tabular-nums; }
  .tools { display: flex; align-items: center; gap: 7px; flex-wrap: wrap; }
  .btn {
    appearance: none;
    border: 1px solid var(--border);
    background: var(--surface);
    color: var(--text-2);
    font: inherit;
    font-size: 12px;
    font-weight: 540;
    padding: 5px 10px;
    border-radius: 8px;
    cursor: pointer;
    text-decoration: none;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    white-space: nowrap;
  }
  .btn:hover { border-color: var(--border-strong); color: var(--text); }
  .btn.active { background: var(--text); color: var(--surface); border-color: var(--text); }
  .btn.accent { color: var(--accent); border-color: color-mix(in srgb, var(--accent) 35%, transparent); }

  .view { display: none; flex-direction: column; gap: 12px; flex: 1; }
  .view.active { display: flex; }

  .card {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 14px;
    box-shadow: var(--shadow-card);
    overflow: hidden;
    display: flex;
    flex-direction: column;
  }
  .card-head {
    padding: 10px 14px;
    background: var(--shell);
    border-bottom: 1px solid var(--border);
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }
  .card-head h2 { font-size: 13px; font-weight: 650; }
  .card-head .hint { font-size: 11.5px; color: var(--text-3); }

  /* Landing: Overview (left 2/3 constellation or status map, right 1/3 decisions/revisit queue, bottom 14d timeline) */
  .ov-main {
    display: grid;
    grid-template-columns: minmax(0, 2fr) minmax(320px, 1fr);
    gap: 12px;
    min-height: 590px;
  }
  @media (max-width: 1080px) { .ov-main { grid-template-columns: 1fr; } }
  .constellation-frame {
    width: 100%;
    height: 100%;
    min-height: 550px;
    border: 0;
    display: block;
    background: var(--bg);
  }
  .right-stack {
    display: grid;
    grid-template-rows: 1fr 1fr;
    gap: 12px;
    min-height: 590px;
  }
  .scroll-list {
    flex: 1;
    overflow-y: auto;
    max-height: 260px;
    padding: 6px 0;
  }
  .q-row {
    padding: 8px 14px;
    border-bottom: 1px solid var(--border);
    cursor: pointer;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .q-row:last-child { border-bottom: 0; }
  .q-row:hover { background: var(--shell); }
  .q-top { display: flex; justify-content: space-between; align-items: baseline; gap: 8px; }
  .q-title { font-weight: 600; font-size: 12.5px; color: var(--text); }
  .q-sub { font-size: 11.5px; color: var(--text-2); display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; }

  .timeline-strip {
    display: flex;
    gap: 8px;
    overflow-x: auto;
    padding: 10px 14px;
  }
  .tl-chip {
    flex: 0 0 250px;
    background: var(--shell);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 8px 10px;
    cursor: pointer;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .tl-chip:hover { border-color: var(--border-strong); }
  .tl-meta { display: flex; justify-content: space-between; gap: 6px; font-size: 11px; color: var(--text-3); }
  .tl-text { font-size: 12px; color: var(--text); display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden; }

  .badge {
    display: inline-flex;
    align-items: center;
    padding: 1px 7px;
    border-radius: 999px;
    font-size: 11px;
    font-weight: 600;
    background: var(--well);
    color: var(--text-2);
    border: 1px solid var(--border);
    white-space: nowrap;
  }
  .b-red { background: var(--bg-red); color: var(--red); border-color: transparent; }
  .b-amber { background: var(--bg-amber); color: var(--amber); border-color: transparent; }
  .b-green { background: var(--bg-green); color: var(--green); border-color: transparent; }
  .b-accent { background: var(--bg-accent); color: var(--accent); border-color: transparent; }

  .dot { width: 8px; height: 8px; border-radius: 50%; display: inline-block; flex-shrink: 0; }
  .d-red { background: var(--red); }
  .d-amber { background: var(--amber); }
  .d-green { background: var(--green); }
  .d-none { background: var(--text-3); opacity: 0.4; }

  .toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 9px 14px;
    background: var(--shell);
    border-bottom: 1px solid var(--border);
    flex-wrap: wrap;
  }
  .chips { display: flex; gap: 6px; flex-wrap: wrap; }
  .chip {
    border: 1px solid var(--border);
    background: var(--surface);
    color: var(--text-2);
    border-radius: 999px;
    padding: 3px 10px;
    font: inherit;
    font-size: 12px;
    cursor: pointer;
  }
  .chip.active { background: var(--text); color: var(--surface); border-color: var(--text); }
  .search {
    border: 1px solid var(--border);
    background: var(--surface);
    color: var(--text);
    border-radius: 8px;
    padding: 5px 10px;
    font: inherit;
    font-size: 12.5px;
    min-width: 240px;
  }
  .search:focus { outline: none; border-color: var(--accent); }

  /* Projects split: list + rich brief inspector */
  .split { display: grid; grid-template-columns: minmax(0, 1.25fr) minmax(360px, 1fr); min-height: 620px; }
  @media (max-width: 1020px) { .split { grid-template-columns: 1fr; } }
  .list-col { overflow-y: auto; max-height: 76vh; border-right: 1px solid var(--border); }
  .inspector { overflow-y: auto; max-height: 76vh; padding: 16px 18px; display: flex; flex-direction: column; gap: 12px; background: var(--shell); }
  .p-row {
    padding: 11px 14px;
    border-bottom: 1px solid var(--border);
    cursor: pointer;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .p-row:hover { background: var(--shell); }
  .p-row.sel { background: var(--bg-accent); }
  .p-row-hd { display: flex; justify-content: space-between; align-items: center; gap: 8px; }
  .p-name { font-weight: 650; font-size: 13.5px; display: inline-flex; align-items: center; gap: 7px; }
  .p-one { font-size: 12px; color: var(--text-2); }
  .p-meta { display: flex; gap: 10px; flex-wrap: wrap; font-size: 11px; color: var(--text-3); }

  .sec { border-top: 1px solid var(--border); padding-top: 10px; display: flex; flex-direction: column; gap: 6px; }
  .sec-t { font-size: 11px; font-weight: 700; color: var(--text-3); letter-spacing: 0.04em; text-transform: uppercase; }
  .ins-box { background: var(--surface); border: 1px solid var(--border); border-radius: 9px; padding: 9px 11px; font-size: 12.5px; }
  .load-strip {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    padding: 7px 10px;
    background: var(--well);
    border: 1px solid var(--border);
    border-radius: 8px;
    font-size: 11.5px;
    color: var(--text-2);
  }

  /* Decisions grid */
  .dec-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(380px, 1fr)); gap: 12px; padding: 14px; }
  .dec-card {
    background: var(--shell);
    border: 1px solid var(--border);
    border-radius: 11px;
    padding: 13px 15px;
    display: flex;
    flex-direction: column;
    gap: 7px;
  }
  .dec-card.hl { box-shadow: 0 0 0 2px var(--accent); }

  /* Recent & Artifacts */
  .recent-grid { display: grid; grid-template-columns: minmax(0, 1.35fr) minmax(320px, 1fr); gap: 12px; }
  @media (max-width: 1020px) { .recent-grid { grid-template-columns: 1fr; } }
  .art-row { padding: 10px 14px; border-bottom: 1px solid var(--border); display: flex; flex-direction: column; gap: 3px; }
  .art-row:last-child { border-bottom: 0; }

  /* Secondary People/Staffing modal-like view */
  .table-wrap { overflow: auto; max-height: 70vh; }
  table { width: 100%; border-collapse: collapse; font-size: 12px; }
  th { position: sticky; top: 0; background: var(--shell); color: var(--text-3); font-weight: 600; text-align: left; padding: 8px 10px; border-bottom: 1px solid var(--border); white-space: nowrap; }
  td { padding: 7px 10px; border-bottom: 1px solid var(--border); }
  .wk { text-align: center; border-radius: 5px; padding: 3px 5px; font-weight: 600; font-variant-numeric: tabular-nums; min-width: 48px; }
  .wk-0 { background: var(--well); color: var(--text-3); }
  .wk-mid { background: var(--bg-green); color: var(--green); }
  .wk-full { background: var(--bg-accent); color: var(--accent); }
  .wk-over { background: var(--bg-red); color: var(--red); }

  .empty { padding: 32px 16px; text-align: center; color: var(--text-3); font-size: 12.5px; }
</style>
</head>
<body>
<div class="page">
  <header class="topbar">
    <div class="brand">
      <span class="brand-title">UnTread</span>
      <span class="brand-meta" id="statusLine">加载中…</span>
    </div>
    <nav class="seg" id="primaryNav">
      <button class="active" data-view="overview" type="button">全景</button>
      <button data-view="projects" type="button">项目<span class="cnt" id="cntProj">0</span></button>
      <button data-view="decisions" type="button">决策<span class="cnt" id="cntDec">0</span></button>
      <button data-view="recent" type="button">近期与原件<span class="cnt" id="cntRec">0</span></button>
    </nav>
    <div class="tools">
      <button class="btn" id="peopleViewBtn" type="button">人脉与排期（辅助）</button>
      <span class="badge" id="scopeBadge"></span>
      <button class="btn" id="themeBtn" type="button">明暗</button>
    </div>
  </header>

  <!-- View 1: Overview (Default landing) -->
  <section class="view active" id="view-overview">
    <div class="ov-main">
      <div class="card" id="constellationCard">
        <div class="card-head">
          <h2 id="ovLeftTitle">宏观全景星图 · 项目脉络与圈层人脉</h2>
          <div class="tools">
            <a class="btn accent" id="openMacroFull" href="macro-constellation.html" target="_blank" style="display:none">全屏星图 ↗</a>
          </div>
        </div>
        <div id="ovLeftBody" style="flex:1;display:flex;flex-direction:column;"></div>
      </div>

      <div class="right-stack">
        <div class="card">
          <div class="card-head">
            <h2>待拍板与复查队列</h2>
            <span class="hint" id="decQueueHint">按到期日排 · 只读</span>
          </div>
          <div class="scroll-list" id="ovDecisionsList"></div>
        </div>
        <div class="card">
          <div class="card-head">
            <h2>项目红黄灯与待定事项</h2>
            <span class="hint" id="projAlertHint">来自 UT-BENCH-v1 简报</span>
          </div>
          <div class="scroll-list" id="ovProjectAlerts"></div>
        </div>
      </div>
    </div>

    <div class="card">
      <div class="card-head">
        <h2>近 14 天动态时间线</h2>
        <span class="hint">点击任意事件跳至「近期与原件」</span>
      </div>
      <div class="timeline-strip" id="ovTimelineStrip"></div>
    </div>
  </section>

  <!-- View 2: Projects (Briefs + 4-Swimlane Ontology Drilldown + subtle staffing strip) -->
  <section class="view" id="view-projects">
    <div class="card">
      <div class="toolbar">
        <div class="chips" id="projChips">
          <button class="chip active" data-pf="all" type="button">全部</button>
          <button class="chip" data-pf="briefed" type="button">重点简报</button>
          <button class="chip" data-pf="risk" type="button">红/黄灯</button>
          <button class="chip" data-pf="ontology" type="button">含四泳道本体</button>
        </div>
        <input class="search" id="projSearch" type="search" placeholder="搜项目名、阶段、阻塞或负责人…" />
      </div>
      <div class="split">
        <div class="list-col" id="projList"></div>
        <aside class="inspector" id="projInspector">
          <div class="empty">选择左侧项目查看 UT-BENCH-v1 简报、核心张力、待拍板事项与四泳道本体入口。</div>
        </aside>
      </div>
    </div>
  </section>

  <!-- View 3: Decisions -->
  <section class="view" id="view-decisions">
    <div class="card">
      <div class="toolbar">
        <div class="chips" id="decChips">
          <button class="chip active" data-df="all" type="button">全部活跃</button>
          <button class="chip" data-df="due" type="button">已到期 / 7天内</button>
          <button class="chip" data-df="confirmed" type="button">Owner 已确认</button>
          <button class="chip" data-df="proposed" type="button">待确认提案</button>
          <button class="chip" data-df="conflict" type="button">含冲突提醒</button>
        </div>
        <input class="search" id="decSearch" type="search" placeholder="筛选决策主题、正文或关联实体…" />
      </div>
      <div class="dec-grid" id="decGrid"></div>
    </div>
  </section>

  <!-- View 4: Recent & Artifacts (+ pending replies + owner wechat digest) -->
  <section class="view" id="view-recent">
    <div class="recent-grid">
      <div class="card">
        <div class="toolbar">
          <div class="chips" id="artChips">
            <button class="chip active" data-ak="all" type="button">全部原件</button>
            <button class="chip" data-ak="feishu_chat" type="button">飞书群/聊</button>
            <button class="chip" data-ak="feishu_mail" type="button">邮件</button>
            <button class="chip" data-ak="repo_doc" type="button">文档/代码</button>
            <button class="chip" data-ak="local_session" type="button">AI会话</button>
          </div>
          <input class="search" id="artSearch" type="search" placeholder="筛选原件标题、摘要或关联项目…" />
        </div>
        <div class="list-col" style="border-right:0;max-height:74vh" id="artList"></div>
      </div>

      <div style="display:flex;flex-direction:column;gap:12px;">
        <div class="card">
          <div class="card-head">
            <h2>待回复线索</h2>
            <span class="hint" id="pendingHint">ut kb pending</span>
          </div>
          <div class="scroll-list" style="max-height:280px" id="pendingList"></div>
        </div>
        <div class="card" id="wechatCard" style="display:none">
          <div class="card-head">
            <h2>微信提纯摘要（Owner）</h2>
            <span class="hint" id="wechatHint"></span>
          </div>
          <div class="scroll-list" style="max-height:320px" id="wechatList"></div>
        </div>
        <div class="card">
          <div class="card-head">
            <h2>底座健康</h2>
            <span class="hint" id="healthGeneratedAt"></span>
          </div>
          <div style="padding:12px 14px;display:flex;flex-direction:column;gap:6px;font-size:12px;color:var(--text-2)" id="healthSummary"></div>
        </div>
      </div>
    </div>
  </section>

  <!-- Secondary View: People Directory & Optional 8530 Staffing Attribute Layer -->
  <section class="view" id="view-people">
    <div class="card">
      <div class="toolbar">
        <div class="chips" id="peopleChips">
          <button class="chip active" data-pm="directory" type="button">人物与人脉目录</button>
          <button class="chip" data-pm="staffing" type="button">8530 排期负载矩阵（辅助）</button>
          <button class="chip" data-pm="overloaded" type="button">本周过载</button>
          <button class="chip" data-pm="idle" type="button">本周空闲</button>
        </div>
        <input class="search" id="peopleSearch" type="search" placeholder="筛选姓名、组织、关联项目或技能标签…" />
      </div>
      <div class="table-wrap" id="peopleTableWrap"></div>
    </div>
  </section>
</div>

<script id="ut-data" type="application/json">__UT_DATA_JSON__</script>
<script>
(() => {
  const D = JSON.parse(document.getElementById('ut-data').textContent);
  const el = (tag, cls, text) => {
    const n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined && text !== null) n.textContent = String(text);
    return n;
  };
  const clear = (node) => { while (node.firstChild) node.removeChild(node.firstChild); };
  const todayMs = Date.parse(D.today + 'T00:00:00Z');
  const dueDelta = (iso) => {
    if (!iso) return null;
    const ms = Date.parse(String(iso).slice(0, 10) + 'T00:00:00Z');
    return Number.isNaN(ms) ? null : Math.round((ms - todayMs) / 86400000);
  };
  const fmtDate = (ms) => {
    if (!ms) return '';
    const d = new Date(ms > 1e11 ? ms : ms * 1000);
    return `${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')} ${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
  };

  // Theme toggle (syncs warm paper / deep charcoal with embedded constellation iframe if same-origin)
  document.getElementById('themeBtn').addEventListener('click', () => {
    const cur = document.documentElement.getAttribute('data-theme');
    const prefersDark = window.matchMedia('(prefers-color-scheme: dark)').matches;
    const next = cur ? (cur === 'dark' ? 'light' : 'dark') : (prefersDark ? 'light' : 'dark');
    document.documentElement.setAttribute('data-theme', next);
    const frame = document.querySelector('iframe.constellation-frame');
    try {
      if (frame && frame.contentDocument) {
        frame.contentDocument.documentElement.classList.toggle('dark', next === 'dark');
      }
    } catch (_) {}
  });

  // Top bar single-line status (no KPI card wall)
  const briefed = D.projects.filter((p) => p.status_level && p.status_level !== 'none');
  const nRed = briefed.filter((p) => p.status_level === 'red').length;
  const nAmber = briefed.filter((p) => p.status_level === 'amber').length;
  const nGreen = briefed.filter((p) => p.status_level === 'green').length;
  const relK = D.overview.relations >= 1000 ? `${(D.overview.relations / 1000).toFixed(1)}k` : `${D.overview.relations}`;
  document.getElementById('statusLine').textContent =
    `${D.overview.artifacts} 原件 · ${D.overview.entities} 实体 · ${relK} 关系 · ${briefed.length} 重点项目（红${nRed} 黄${nAmber} 绿${nGreen}）· ${D.decisions.length} 活跃决策`;
  document.getElementById('scopeBadge').textContent = `Scope: ${D.scope}`;
  document.getElementById('cntProj').textContent = D.projects.length;
  document.getElementById('cntDec').textContent = D.decisions.length;
  document.getElementById('cntRec').textContent = D.recent.length;

  function showView(name) {
    document.querySelectorAll('#primaryNav button').forEach((b) => b.classList.toggle('active', b.dataset.view === name));
    document.getElementById('peopleViewBtn').classList.toggle('active', name === 'people');
    document.querySelectorAll('.view').forEach((v) => v.classList.toggle('active', v.id === `view-${name}`));
  }
  document.getElementById('primaryNav').addEventListener('click', (ev) => {
    const b = ev.target.closest('button[data-view]');
    if (b) showView(b.dataset.view);
  });
  document.getElementById('peopleViewBtn').addEventListener('click', () => {
    showView('people');
    renderPeople();
  });

  // ---- View 1: Overview ----
  const ovLeftBody = document.getElementById('ovLeftBody');
  if (D.has_macro_constellation) {
    document.getElementById('openMacroFull').style.display = 'inline-flex';
    const iframe = document.createElement('iframe');
    iframe.className = 'constellation-frame';
    iframe.src = 'macro-constellation.html?embed=1';
    iframe.title = 'UnTread 宏观全景星图';
    ovLeftBody.appendChild(iframe);
  } else {
    document.getElementById('ovLeftTitle').textContent = '重点项目态势全景（点击下钻）';
    const wrap = el('div', 'scroll-list');
    wrap.style.maxHeight = '550px';
    (briefed.length ? briefed : D.projects.slice(0, 16)).forEach((p) => {
      const row = el('div', 'q-row');
      row.addEventListener('click', () => {
        selectedProjSlug = p.slug;
        showView('projects');
        renderProjects();
      });
      const top = el('div', 'q-top');
      const left = el('span', 'p-name');
      left.appendChild(el('span', `dot d-${p.status_level || 'none'}`));
      left.appendChild(document.createTextNode(p.name));
      top.appendChild(left);
      if (p.status_label) top.appendChild(el('span', `badge ${p.status_level === 'red' ? 'b-red' : (p.status_level === 'amber' ? 'b-amber' : 'b-green')}`, p.status_label));
      row.appendChild(top);
      row.appendChild(el('div', 'q-sub', p.one_liner || p.summary || p.stage || ''));
      wrap.appendChild(row);
    });
    ovLeftBody.appendChild(wrap);
  }

  // Right-top: Decisions queue sorted by revisit_at (`DecisionWithCalibration` flattens DecisionRecord)
  const decOf = (item) => (item && item.decision) ? item.decision : (item || {});
  const sortedDecisions = [...D.decisions].sort((a, b) => {
    const da = dueDelta(decOf(a).revisit_at);
    const db = dueDelta(decOf(b).revisit_at);
    if (da !== null && db !== null) return da - db;
    if (da !== null) return -1;
    if (db !== null) return 1;
    return 0;
  });
  const ovDecList = document.getElementById('ovDecisionsList');
  if (!sortedDecisions.length) {
    ovDecList.appendChild(el('div', 'empty', '暂无活跃决策'));
  } else {
    sortedDecisions.slice(0, 18).forEach((item) => {
      const d = decOf(item);
      const row = el('div', 'q-row');
      row.addEventListener('click', () => {
        highlightedDecisionKey = d.decision_key;
        showView('decisions');
        renderDecisions();
      });
      const top = el('div', 'q-top');
      top.appendChild(el('span', 'q-title', d.topic || d.decision_key || '未命名决策'));
      const dd = dueDelta(d.revisit_at);
      if (dd !== null) {
        const cls = dd < 0 ? 'b-red' : (dd <= 7 ? 'b-amber' : '');
        top.appendChild(el('span', `badge ${cls}`, dd < 0 ? `超期${-dd}天` : d.revisit_at.slice(5, 10)));
      } else if (d.status === 'proposed') {
        top.appendChild(el('span', 'badge b-amber', '待确认'));
      }
      row.appendChild(top);
      row.appendChild(el('div', 'q-sub', d.decision_text || ''));
      ovDecList.appendChild(row);
    });
  }

  // Right-bottom: Project red/amber alerts & decisionsNeeded
  const ovProjAlerts = document.getElementById('ovProjectAlerts');
  const attentionProjs = D.projects.filter((p) => p.status_level === 'red' || p.status_level === 'amber' || (p.decisions_needed && p.decisions_needed.length));
  if (!attentionProjs.length) {
    ovProjAlerts.appendChild(el('div', 'empty', '当前无红/黄灯项目告警'));
  } else {
    attentionProjs.slice(0, 16).forEach((p) => {
      const row = el('div', 'q-row');
      row.addEventListener('click', () => {
        selectedProjSlug = p.slug;
        showView('projects');
        renderProjects();
      });
      const top = el('div', 'q-top');
      const nm = el('span', 'q-title');
      nm.style.display = 'inline-flex'; nm.style.alignItems = 'center'; nm.style.gap = '6px';
      nm.appendChild(el('span', `dot d-${p.status_level || 'none'}`));
      nm.appendChild(document.createTextNode(p.name));
      top.appendChild(nm);
      if (p.bench_score !== null && p.bench_score !== undefined) {
        top.appendChild(el('span', `badge ${p.status_level === 'red' ? 'b-red' : 'b-amber'}`, `${p.bench_grade || ''} ${p.bench_score.toFixed(0)}`));
      }
      row.appendChild(top);
      const nextDec = (p.decisions_needed && p.decisions_needed[0]) ? `待定：${p.decisions_needed[0].topic}` : (p.one_liner || p.summary);
      row.appendChild(el('div', 'q-sub', nextDec));
      ovProjAlerts.appendChild(row);
    });
  }

  // Bottom strip: 14-day timeline events (de-emphasize routine [8580] bot scorecards when real events exist)
  const strip = document.getElementById('ovTimelineStrip');
  const humanEvents = D.timeline.filter((ev) => !String(ev.summary || '').startsWith('[8580]'));
  const tlShow = humanEvents.length >= 4 ? humanEvents : D.timeline;
  if (!tlShow.length) {
    strip.appendChild(el('div', 'empty', '近 14 天暂无时间线事件'));
  } else {
    tlShow.slice(0, 24).forEach((ev) => {
      const chip = el('div', 'tl-chip');
      chip.addEventListener('click', () => { showView('recent'); });
      const m = el('div', 'tl-meta');
      m.appendChild(el('span', '', ev.kind || 'event'));
      m.appendChild(el('span', '', (ev.ts || '').slice(5, 16).replace('T', ' ')));
      chip.appendChild(m);
      chip.appendChild(el('div', 'tl-text', ev.summary || ''));
      strip.appendChild(chip);
    });
  }

  // ---- View 2: Projects ----
  let projFilter = 'all';
  let projQuery = '';
  let selectedProjSlug = D.projects.length ? D.projects[0].slug : null;

  function renderProjectInspector(p) {
    const box = document.getElementById('projInspector');
    clear(box);
    if (!p) {
      box.appendChild(el('div', 'empty', '选择左侧项目查看详情。'));
      return;
    }
    const hd = el('div', 'p-row-hd');
    const title = el('h2', '', p.name);
    title.style.fontSize = '16px';
    hd.appendChild(title);
    if (p.ontology_href) {
      const a = el('a', 'btn accent', '打开四泳道本体 →');
      a.href = p.ontology_href;
      hd.appendChild(a);
    }
    box.appendChild(hd);

    const badges = el('div', 'chips');
    if (p.status_label) badges.appendChild(el('span', `badge ${p.status_level === 'red' ? 'b-red' : (p.status_level === 'amber' ? 'b-amber' : 'b-green')}`, p.status_label));
    if (p.bench_score !== null && p.bench_score !== undefined) badges.appendChild(el('span', 'badge', `UT-BENCH ${p.bench_grade || ''} (${p.bench_score.toFixed(1)})`));
    if (p.stage) badges.appendChild(el('span', 'badge', p.stage));
    if (p.doc_count) badges.appendChild(el('span', 'badge', `${p.doc_count} 原件`));
    box.appendChild(badges);

    if (p.one_liner || p.summary) {
      box.appendChild(el('div', 'ins-box', p.one_liner || p.summary));
    }

    if (p.decisions_needed && p.decisions_needed.length) {
      const sec = el('div', 'sec');
      sec.appendChild(el('div', 'sec-t', `待拍板事项 (${p.decisions_needed.length})`));
      p.decisions_needed.forEach((dn) => {
        const b = el('div', 'ins-box');
        b.appendChild(el('div', 'q-title', dn.topic || ''));
        if (dn.context) b.appendChild(el('div', 'q-sub', dn.context));
        sec.appendChild(b);
      });
      box.appendChild(sec);
    }

    if (p.blockers && p.blockers.length) {
      const sec = el('div', 'sec');
      sec.appendChild(el('div', 'sec-t', `核心阻塞 (${p.blockers.length})`));
      p.blockers.forEach((bl) => {
        const b = el('div', 'ins-box');
        const t = el('div', 'q-top');
        t.appendChild(el('span', 'q-title', bl.title || ''));
        if (bl.severity) t.appendChild(el('span', 'badge b-red', bl.severity));
        b.appendChild(t);
        if (bl.impact) b.appendChild(el('div', 'q-sub', bl.impact));
        sec.appendChild(b);
      });
      box.appendChild(sec);
    }

    if (p.deadlines && p.deadlines.length) {
      const sec = el('div', 'sec');
      sec.appendChild(el('div', 'sec-t', '关键死线'));
      p.deadlines.forEach((dl) => {
        const b = el('div', 'ins-box');
        b.textContent = `${dl.date || ''} · ${dl.event || ''}${dl.status ? '（' + dl.status + '）' : ''}`;
        sec.appendChild(b);
      });
      box.appendChild(sec);
    }

    if (p.key_people && p.key_people.length) {
      const sec = el('div', 'sec');
      sec.appendChild(el('div', 'sec-t', '关键干系人'));
      p.key_people.forEach((kp) => {
        const b = el('div', 'ins-box');
        b.textContent = `${kp.name || ''}（${kp.role || ''}）${kp.focus ? ' — ' + kp.focus : ''}`;
        sec.appendChild(b);
      });
      box.appendChild(sec);
    }

    // Related decisions from sidecar ledger
    const relDecs = D.decisions.filter((x) => p.entity_id && decOf(x).entity_id === p.entity_id);
    if (relDecs.length) {
      const sec = el('div', 'sec');
      sec.appendChild(el('div', 'sec-t', `决策账本关联 (${relDecs.length})`));
      relDecs.forEach((item) => {
        const d = decOf(item);
        const b = el('div', 'ins-box');
        b.style.cursor = 'pointer';
        b.addEventListener('click', () => {
          highlightedDecisionKey = d.decision_key;
          showView('decisions');
          renderDecisions();
        });
        b.appendChild(el('div', 'q-title', d.topic));
        b.appendChild(el('div', 'q-sub', d.decision_text));
        sec.appendChild(b);
      });
      box.appendChild(sec);
    }

    // Subtle 1-row staffing attribute strip at bottom (never dominates the card)
    if (p.now_people > 0 || p.ahead_confirmed_pw > 0 || p.owner || p.architect) {
      const sec = el('div', 'sec');
      sec.appendChild(el('div', 'sec-t', '8530 排期负载（辅助属性）'));
      const strip = el('div', 'load-strip');
      const parts = [
        p.architect ? `Arch: ${p.architect}` : null,
        p.owner ? `Owner: ${p.owner}` : null,
        `本周 ${p.now_people} 人 · ${p.now_total_fte.toFixed(2)} FTE`,
        p.ahead_confirmed_pw > 0 ? `未来 ${p.ahead_confirmed_pw.toFixed(1)} pw` : null,
      ].filter(Boolean);
      strip.appendChild(el('span', '', parts.join(' · ')));
      if (p.alerts && p.alerts.length) {
        strip.appendChild(el('span', 'badge b-amber', `${p.alerts.length} 条排期提示`));
      }
      sec.appendChild(strip);
      box.appendChild(sec);
    }
  }

  function renderProjects() {
    const listEl = document.getElementById('projList');
    clear(listEl);
    const q = projQuery.trim().toLowerCase();
    const list = D.projects.filter((p) => {
      if (projFilter === 'briefed' && p.status_level === 'none') return false;
      if (projFilter === 'risk' && !(p.status_level === 'red' || p.status_level === 'amber')) return false;
      if (projFilter === 'ontology' && !p.ontology_href) return false;
      if (q) {
        const hay = [p.name, p.code || '', p.stage, p.one_liner, p.summary, p.architect || '', p.owner || ''].join(' ').toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    if (!list.length) {
      listEl.appendChild(el('div', 'empty', '没有符合条件的项目'));
      return;
    }
    let activeProj = list.find((p) => p.slug === selectedProjSlug) || list[0];
    selectedProjSlug = activeProj.slug;
    list.forEach((p) => {
      const row = el('div', `p-row${p.slug === selectedProjSlug ? ' sel' : ''}`);
      row.addEventListener('click', () => {
        selectedProjSlug = p.slug;
        renderProjects();
      });
      const hd = el('div', 'p-row-hd');
      const nm = el('span', 'p-name');
      nm.appendChild(el('span', `dot d-${p.status_level || 'none'}`));
      nm.appendChild(document.createTextNode(p.name));
      hd.appendChild(nm);
      const right = el('span', 'chips');
      if (p.status_label) right.appendChild(el('span', `badge ${p.status_level === 'red' ? 'b-red' : (p.status_level === 'amber' ? 'b-amber' : 'b-green')}`, p.status_label));
      if (p.ontology_href) right.appendChild(el('span', 'badge b-accent', '四泳道'));
      hd.appendChild(right);
      row.appendChild(hd);
      if (p.one_liner || p.summary) row.appendChild(el('div', 'p-one', p.one_liner || p.summary));
      const meta = el('div', 'p-meta');
      if (p.stage) meta.appendChild(el('span', '', p.stage));
      if (p.doc_count) meta.appendChild(el('span', '', `${p.doc_count} 原件`));
      if (p.blockers && p.blockers.length) meta.appendChild(el('span', '', `${p.blockers.length} 阻塞`));
      if (p.now_total_fte > 0) meta.appendChild(el('span', '', `本周 ${p.now_total_fte.toFixed(2)} FTE`));
      row.appendChild(meta);
      listEl.appendChild(row);
    });
    renderProjectInspector(activeProj);
  }
  document.getElementById('projChips').addEventListener('click', (ev) => {
    const c = ev.target.closest('.chip');
    if (!c) return;
    projFilter = c.dataset.pf;
    document.querySelectorAll('#projChips .chip').forEach((x) => x.classList.toggle('active', x === c));
    renderProjects();
  });
  document.getElementById('projSearch').addEventListener('input', (ev) => {
    projQuery = ev.target.value || '';
    renderProjects();
  });

  // ---- View 3: Decisions ----
  let decFilter = 'all';
  let decQuery = '';
  let highlightedDecisionKey = null;

  function renderDecisions() {
    const grid = document.getElementById('decGrid');
    clear(grid);
    const q = decQuery.trim().toLowerCase();
    const list = sortedDecisions.filter((item) => {
      const d = decOf(item);
      const dd = dueDelta(d.revisit_at);
      if (decFilter === 'due' && !(dd !== null && dd <= 7)) return false;
      if (decFilter === 'confirmed' && d.trust !== 'owner_confirmed') return false;
      if (decFilter === 'proposed' && d.status !== 'proposed') return false;
      if (decFilter === 'conflict' && !(item.conflict_warnings && item.conflict_warnings.length)) return false;
      if (q) {
        const hay = [d.topic, d.decision_text, d.expected_outcome, d.entity_id || '', d.domain || ''].join(' ').toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    if (!list.length) {
      grid.appendChild(el('div', 'empty', '没有符合条件的决策记录'));
      return;
    }
    list.forEach((item) => {
      const d = decOf(item);
      const card = el('article', `dec-card${highlightedDecisionKey === d.decision_key ? ' hl' : ''}`);
      const hd = el('div', 'q-top');
      hd.appendChild(el('div', 'q-title', d.topic || d.decision_key));
      const bwrap = el('div', 'chips');
      bwrap.appendChild(el('span', `badge ${d.trust === 'owner_confirmed' ? 'b-green' : 'b-amber'}`, d.trust === 'owner_confirmed' ? 'Owner确认' : '待确认'));
      const dd = dueDelta(d.revisit_at);
      if (dd !== null) {
        const cls = dd < 0 ? 'b-red' : (dd <= 7 ? 'b-amber' : '');
        bwrap.appendChild(el('span', `badge ${cls}`, dd < 0 ? `超期 ${-dd} 天` : `复查 ${d.revisit_at.slice(0, 10)}`));
      }
      hd.appendChild(bwrap);
      card.appendChild(hd);
      card.appendChild(el('div', '', d.decision_text || ''));
      if (d.expected_outcome) card.appendChild(el('div', 'q-sub', `预期验证：${d.expected_outcome}`));
      const meta = el('div', 'p-meta');
      meta.appendChild(el('span', '', d.decision_key));
      if (d.entity_id) {
        const linked = D.projects.find((p) => p.entity_id === d.entity_id);
        if (linked) {
          const btn = el('button', 'chip', `项目：${linked.name} →`);
          btn.type = 'button';
          btn.addEventListener('click', () => {
            selectedProjSlug = linked.slug;
            showView('projects');
            renderProjects();
          });
          meta.appendChild(btn);
        } else {
          meta.appendChild(el('span', '', d.entity_id));
        }
      }
      card.appendChild(meta);
      if (item.conflict_warnings && item.conflict_warnings.length) {
        item.conflict_warnings.forEach((w) => {
          card.appendChild(el('div', 'badge b-red', `冲突提醒：与 ${w.conflicting_topic}`));
        });
      }
      grid.appendChild(card);
    });
  }
  document.getElementById('decChips').addEventListener('click', (ev) => {
    const c = ev.target.closest('.chip');
    if (!c) return;
    decFilter = c.dataset.df;
    document.querySelectorAll('#decChips .chip').forEach((x) => x.classList.toggle('active', x === c));
    renderDecisions();
  });
  document.getElementById('decSearch').addEventListener('input', (ev) => {
    decQuery = ev.target.value || '';
    renderDecisions();
  });

  // ---- View 4: Recent & Artifacts ----
  let artKind = 'all';
  let artQuery = '';
  function renderArtifacts() {
    const box = document.getElementById('artList');
    clear(box);
    const q = artQuery.trim().toLowerCase();
    const list = D.recent.filter((a) => {
      if (artKind !== 'all' && a.kind !== artKind) return false;
      if (q) {
        const hay = [a.title, a.summary, a.entity_name || '', a.domain, a.kind].join(' ').toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    if (!list.length) {
      box.appendChild(el('div', 'empty', '近 14 天没有匹配的原件'));
      return;
    }
    list.forEach((a) => {
      const row = el('div', 'art-row');
      const top = el('div', 'q-top');
      top.appendChild(el('span', 'q-title', a.title));
      top.appendChild(el('span', 'badge', `${a.kind} · ${fmtDate(a.mtime_ms)}`));
      row.appendChild(top);
      if (a.summary) row.appendChild(el('div', 'q-sub', a.summary));
      const meta = el('div', 'p-meta');
      if (a.entity_name) meta.appendChild(el('span', '', a.entity_name));
      meta.appendChild(el('span', '', a.domain));
      row.appendChild(meta);
      box.appendChild(row);
    });
  }
  document.getElementById('artChips').addEventListener('click', (ev) => {
    const c = ev.target.closest('.chip');
    if (!c) return;
    artKind = c.dataset.ak;
    document.querySelectorAll('#artChips .chip').forEach((x) => x.classList.toggle('active', x === c));
    renderArtifacts();
  });
  document.getElementById('artSearch').addEventListener('input', (ev) => {
    artQuery = ev.target.value || '';
    renderArtifacts();
  });

  // Pending replies
  const pendBox = document.getElementById('pendingList');
  if (!D.pending.length) {
    pendBox.appendChild(el('div', 'empty', '暂无待回复线索'));
  } else {
    document.getElementById('pendingHint').textContent = `${D.pending.length} 条`;
    D.pending.forEach((item) => {
      const row = el('div', 'q-row');
      const top = el('div', 'q-top');
      top.appendChild(el('span', 'q-title', item.conversation_title || item.sender));
      top.appendChild(el('span', `badge ${item.priority === 'high' ? 'b-red' : 'b-amber'}`, item.waiting_human));
      row.appendChild(top);
      row.appendChild(el('div', 'q-sub', `${item.sender}: ${item.last_message_summary}`));
      pendBox.appendChild(row);
    });
  }

  // Owner Wechat digest
  if (D.wechat_digest) {
    document.getElementById('wechatCard').style.display = 'flex';
    document.getElementById('wechatHint').textContent = `近 ${D.wechat_digest.lookbackDays || 7} 天 · 已滤广告 ${D.wechat_digest.filteredAdArticles || 0}`;
    const wl = document.getElementById('wechatList');
    const items = [
      ...(D.wechat_digest.kennyWatch || []).map((x) => ({ tag: 'Kenny信号', title: x.chat || x.sender || '微信', body: x.summary || x.text || '' })),
      ...(D.wechat_digest.workGroups || []).map((x) => ({ tag: '工作群', title: x.chat || x.name || '', body: x.summary || (x.topics || []).join('；') })),
      ...(D.wechat_digest.intelDigest || []).map((x) => ({ tag: '情报', title: x.chat || x.topic || '', body: x.summary || '' })),
    ];
    if (!items.length) wl.appendChild(el('div', 'empty', '暂无提纯条目'));
    items.slice(0, 14).forEach((it) => {
      const row = el('div', 'q-row');
      const top = el('div', 'q-top');
      top.appendChild(el('span', 'q-title', it.title));
      top.appendChild(el('span', 'badge', it.tag));
      row.appendChild(top);
      row.appendChild(el('div', 'q-sub', it.body));
      wl.appendChild(row);
    });
  }

  // Health summary
  document.getElementById('healthGeneratedAt').textContent = D.generated_at;
  const hs = document.getElementById('healthSummary');
  const enrichedPct = D.health.total_people_entities > 0
    ? Math.round((1 - D.health.placeholder_people_entities / D.health.total_people_entities) * 100) : 0;
  const mappedPct = D.health.total_staffing_projects > 0
    ? Math.round((D.health.mapped_staffing_projects / D.health.total_staffing_projects) * 100) : 0;
  [
    `检索分片：${D.overview.chunks} · 语义主张：${D.overview.claims}`,
    `非空壳人物实体：${enrichedPct}%（空壳 ${D.health.placeholder_people_entities} / ${D.health.total_people_entities}）`,
    `8530 排期映射：${mappedPct}%（${D.health.mapped_staffing_projects} / ${D.health.total_staffing_projects}）`,
    `排期池概况：在册 ${D.staffing_status.roster_count || 0} · 过载 ${D.staffing_status.overloaded_this_week || 0} · 空闲 ${D.staffing_status.idle_this_week || 0}`,
  ].forEach((t) => hs.appendChild(el('div', '', t)));

  // ---- Secondary View: People Directory & Optional Staffing Matrix ----
  let peopleMode = 'directory';
  let peopleQuery = '';
  const weeks = D.weeks || [];

  function renderPeople() {
    const wrap = document.getElementById('peopleTableWrap');
    clear(wrap);
    const q = peopleQuery.trim().toLowerCase();
    let list = [...D.people];
    if (peopleMode === 'staffing') {
      list = list.filter((p) => p.staffing).sort((a, b) => (b.staffing.this_week_pct - a.staffing.this_week_pct));
    } else if (peopleMode === 'overloaded') {
      list = list.filter((p) => p.staffing && (p.staffing.overloaded || p.staffing.overloaded_any_week));
    } else if (peopleMode === 'idle') {
      list = list.filter((p) => p.staffing && p.staffing.idle);
    }
    if (q) {
      list = list.filter((p) => {
        const wp = p.work_profile;
        const hay = [p.name, p.id, p.summary, ...(p.orgs || []), ...(p.projects || []), ...((wp && wp.tags) || [])].join(' ').toLowerCase();
        return hay.includes(q);
      });
    }
    if (!list.length) {
      wrap.appendChild(el('div', 'empty', '没有符合条件的人物'));
      return;
    }
    const tbl = document.createElement('table');
    const thead = document.createElement('thead');
    const htr = document.createElement('tr');
    const showMatrix = peopleMode !== 'directory';
    const cols = showMatrix ? ['姓名 / 组织', '本周负载', ...weeks.map((w) => w.slice(5))] : ['姓名 / 组织', '摘要', '关联项目', '文档', '排期属性'];
    cols.forEach((c) => htr.appendChild(el('th', '', c)));
    thead.appendChild(htr);
    tbl.appendChild(thead);
    const tbody = document.createElement('tbody');
    list.forEach((p) => {
      const tr = document.createElement('tr');
      const td1 = document.createElement('td');
      td1.appendChild(el('div', 'q-title', p.name));
      td1.appendChild(el('div', 'q-sub', (p.orgs || []).join(' / ')));
      tr.appendChild(td1);
      const s = p.staffing;
      if (showMatrix) {
        const tdSt = document.createElement('td');
        if (s && s.overloaded) tdSt.appendChild(el('span', 'badge b-red', `${s.this_week_pct}% (${s.concurrent_locks}锁)`));
        else if (s && s.idle) tdSt.appendChild(el('span', 'badge b-green', '空闲'));
        else if (s) tdSt.appendChild(el('span', 'badge b-accent', `${s.this_week_pct}%`));
        else tdSt.textContent = '—';
        tr.appendChild(tdSt);
        const wmap = new Map(((s && s.weeks) || []).map((w) => [w.week, w]));
        weeks.forEach((wk) => {
          const td = document.createElement('td');
          const w = wmap.get(wk);
          if (!w || w.total_pct === 0) td.appendChild(el('div', 'wk wk-0', '—'));
          else {
            const cls = w.overloaded ? 'wk-over' : (w.total_pct >= 100 ? 'wk-full' : 'wk-mid');
            const c = el('div', `wk ${cls}`, `${w.total_pct}%`);
            c.title = (w.slots || []).map((sl) => `${sl.project} ${sl.pct}%`).join('\n');
            td.appendChild(c);
          }
          tr.appendChild(td);
        });
      } else {
        tr.appendChild(el('td', '', p.summary || '—'));
        tr.appendChild(el('td', '', (p.projects || []).slice(0, 4).join(' · ') || '—'));
        tr.appendChild(el('td', '', p.doc_count || 0));
        const tdS = document.createElement('td');
        if (s && s.overloaded) tdS.appendChild(el('span', 'badge b-red', `过载 ${s.this_week_pct}%`));
        else if (s && s.idle) tdS.appendChild(el('span', 'badge b-green', '空闲'));
        else if (s) tdS.appendChild(el('span', 'badge', `${s.this_week_pct}%`));
        else tdS.textContent = '—';
        tr.appendChild(tdS);
      }
      tbody.appendChild(tr);
    });
    tbl.appendChild(tbody);
    wrap.appendChild(tbl);
  }
  document.getElementById('peopleChips').addEventListener('click', (ev) => {
    const c = ev.target.closest('.chip');
    if (!c) return;
    peopleMode = c.dataset.pm;
    document.querySelectorAll('#peopleChips .chip').forEach((x) => x.classList.toggle('active', x === c));
    renderPeople();
  });
  document.getElementById('peopleSearch').addEventListener('input', (ev) => {
    peopleQuery = ev.target.value || '';
    renderPeople();
  });

  renderProjects();
  renderDecisions();
  renderArtifacts();
})();
</script>
</body>
</html>
"##;
