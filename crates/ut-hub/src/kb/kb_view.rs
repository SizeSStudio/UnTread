//! Zero-dependency, strictly read-only static HTML dashboard generator (`ut kb view`).
//!
//! Reads exclusively over OS read-only connections (`ReadPool` / `ut-decisions.sqlite`) and
//! produces self-contained offline HTML under `$UT_HOME/views/` (or `--out`):
//! - `index.html`: 4-tab read-only workbench (Staffing 9-week matrix, Projects & Ontology links,
//!   Decisions & Calibration ledger, KB & Graph health).
//! - `projects/<slug>.html`: per-project 4-swimlane ontology & artifacts view powered by
//!   [`super::ontology_view::render_project_ontology_html`].
//!
//! Privacy boundary:
//! - Under `KbScope::WorkOnly`, `agent-home/self/people.yaml` is NEVER loaded, `private` decisions
//!   are excluded, `macro-constellation.html` is NOT copied, and serialized payloads are checked
//!   against `ScopePolicy::contains_sentinel`.
//! - Generated HTML files are written with mode `0600` on Unix.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use ut_kb::decisions::{RecallQuery, recall_decisions};
use ut_kb::model::AccessScope;
use ut_kb::ontology::people_directory_filtered_with_policy;
use ut_kb::policy::ScopePolicy;
use ut_kb::runtime_config::UtRuntimeConfig;
use ut_kb::search::overview_with_policy;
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
    total_people_entities: usize,
    placeholder_people_entities: usize,
    mapped_staffing_projects: usize,
    total_staffing_projects: usize,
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
        r#"<div style="position:sticky;top:0;z-index:999;display:flex;justify-content:space-between;align-items:center;padding:7px 16px;background:var(--surface-2,#1b2028);border-bottom:1px solid var(--border,rgba(255,255,255,.1));font-size:12px;"><a href="{back_href}" style="color:var(--c-ws,#0d9488);font-weight:650;text-decoration:none;">← 返回 UnTread 只读总览</a><span style="color:var(--muted,#939eb0);">项目本体四泳道视图 · 只读快照</span></div>"#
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
            total_people_entities: 0,
            placeholder_people_entities: 0,
            mapped_staffing_projects: 0,
            total_staffing_projects: 0,
        };
    };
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
        total_people_entities: total_people.max(0) as usize,
        placeholder_people_entities: placeholder_people.max(0) as usize,
        mapped_staffing_projects: mapped_sp.max(0) as usize,
        total_staffing_projects: total_sp.max(0) as usize,
    }
}

struct WorkProjectMeta {
    name: String,
    summary: String,
    aliases: Vec<String>,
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
        "SELECT e.id, e.name, e.summary, e.aliases_json
         FROM entities e
         WHERE e.kind='project' AND {}
         ORDER BY e.name ASC",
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
            },
        );
    }
    map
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

    // Privacy gate: ONLY pass `home` (which loads `self/people.yaml`) when `scope == KbScope::Owner`.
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

/// Generates the complete read-only static HTML workbench (`index.html` + per-project ontology pages).
pub fn generate_kb_views(opts: &KbViewOptions<'_>) -> Result<KbViewReport, String> {
    let pool = ReadPool::open(opts.kb_db).map_err(|e| format!("opening KB: {e}"))?;
    let access = scope_to_access(opts.scope);

    // 1. KB overview + staffing status + health metrics.
    let overview = overview_with_policy(&pool, access, opts.policy)
        .map_err(|e| format!("kb overview: {e}"))?;
    let st_status: StaffingStatusReport =
        staffing_status(&pool, None).map_err(|e| format!("staffing status: {e}"))?;
    let health = query_health_metrics(&pool);

    // 2. Scoped people directory (up to 100 enriched people; prioritize roster/staffing members).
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

    // 3. Projects: combine staffing projects + work project entities, render per-project ontology HTML.
    let staffing_projects: Vec<ProjectStaffingContext> =
        list_project_staffing_contexts(&pool, None).map_err(|e| format!("staffing projects: {e}"))?;
    let work_entities = load_work_project_entities(&pool, access, opts.policy);

    let owner_home = if opts.scope == KbScope::Owner {
        opts.home
    } else {
        None
    };

    let projects_dir = opts.out_dir.join("projects");
    let mut rendered_pages = 0usize;
    let mut used_slugs: HashSet<String> = HashSet::new();
    let mut seen_eids: HashSet<String> = HashSet::new();
    let mut project_rows: Vec<ProjectRowView> = Vec::new();

    for sp in staffing_projects {
        let eid = sp.project_entity_id.clone();
        let (ent_summary, aliases, canonical_slug_src) = if let Some(ref id) = eid {
            seen_eids.insert(id.clone());
            if let Some(meta) = work_entities.get(id) {
                (
                    meta.summary.clone(),
                    meta.aliases.clone(),
                    id.strip_prefix("ent:proj:")
                        .unwrap_or(&meta.name)
                        .to_owned(),
                )
            } else {
                (String::new(), Vec::new(), sp.project_name.clone())
            }
        } else {
            (String::new(), Vec::new(), sp.project_name.clone())
        };

        let mut slug = safe_slug(&canonical_slug_src);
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
            && eid.is_some()
            && let Ok(raw_html) = render_project_ontology_html(
                owner_home,
                opts.kb_db,
                &canonical_slug_src,
                &sp.project_name,
                if ent_summary.is_empty() {
                    None
                } else {
                    Some(ent_summary.as_str())
                },
                &aliases,
            )
            && (opts.scope != KbScope::WorkOnly || !opts.policy.contains_sentinel(&raw_html))
        {
            let page_html = inject_back_banner(&raw_html, "../index.html");
            let page_path = projects_dir.join(format!("{slug}.html"));
            write_private_html(&page_path, &page_html)?;
            ontology_href = Some(format!("projects/{slug}.html"));
            rendered_pages += 1;
        }

        let row = ProjectRowView {
            name: sp.project_name,
            slug,
            entity_id: eid,
            code: sp.project_code,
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
            ontology_href,
            summary: ent_summary,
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

    // Add top non-staffing work projects that have ontology pages (up to cap).
    let mut extra_projects: Vec<(&String, &WorkProjectMeta)> = work_entities
        .iter()
        .filter(|(id, _)| !seen_eids.contains(*id))
        .collect();
    extra_projects.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    for (id, meta) in extra_projects.into_iter().take(24) {
        let name = &meta.name;
        let summary = &meta.summary;
        let aliases = &meta.aliases;
        if rendered_pages >= opts.max_project_pages {
            break;
        }
        let slug_src = id.strip_prefix("ent:proj:").unwrap_or(id);
        let slug = safe_slug(slug_src);
        if used_slugs.contains(&slug) {
            continue;
        }
        let Ok(raw_html) = render_project_ontology_html(
            owner_home,
            opts.kb_db,
            slug_src,
            name,
            if summary.trim().is_empty() {
                None
            } else {
                Some(summary.as_str())
            },
            aliases,
        ) else {
            continue;
        };
        if opts.scope == KbScope::WorkOnly && opts.policy.contains_sentinel(&raw_html) {
            continue;
        }
        used_slugs.insert(slug.clone());
        let page_html = inject_back_banner(&raw_html, "../index.html");
        write_private_html(&projects_dir.join(format!("{slug}.html")), &page_html)?;
        rendered_pages += 1;
        project_rows.push(ProjectRowView {
            name: name.clone(),
            slug: slug.clone(),
            entity_id: Some(id.clone()),
            code: None,
            owner: None,
            architect: None,
            backup: None,
            now_people: 0,
            now_confirmed_fte: 0.0,
            now_pending_fte: 0.0,
            now_total_fte: 0.0,
            ahead_confirmed_pw: 0.0,
            ahead_pending_pw: 0.0,
            members_this_week: Vec::new(),
            alerts: Vec::new(),
            ontology_href: Some(format!("projects/{slug}.html")),
            summary: summary.clone(),
        });
    }

    // 4. Decisions (open + proposed under Owner; WorkOnly strictly filtered).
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
            if opts.scope == KbScope::WorkOnly
                && opts.policy.contains_sentinel(&val.to_string())
            {
                continue;
            }
            decisions_json.push(val);
        }
    }

    // 5. Optional macro constellation link (Owner-only copy so relative link works offline).
    let mut has_macro_constellation = false;
    if opts.scope == KbScope::Owner
        && let Some(h) = opts.home
    {
        let macro_src = h.join("briefs").join("macro-constellation.html");
        if macro_src.is_file()
            && let Ok(macro_html) = std::fs::read_to_string(&macro_src)
        {
            let macro_dst = opts.out_dir.join("macro-constellation.html");
            write_private_html(&macro_dst, &macro_html)?;
            has_macro_constellation = true;
        }
    }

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
            "events": overview.events,
            "claims": overview.claims,
        },
        "health": health,
        "staffing_status": st_status,
        "weeks": weeks_header,
        "people": people_json,
        "projects": project_rows,
        "decisions": decisions_json,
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
<title>UnTread · 只读知识与排期工作台</title>
<style>
  :root {
    --bg:#f5f6f8; --surface:#ffffff; --surface-2:#eef1f5; --border:rgba(15,23,42,.10); --border-s:rgba(15,23,42,.22);
    --text:#131822; --muted:#525d70; --subtle:#7a8599;
    --accent:#0d9488; --blue:#2563eb; --amber:#b45309; --red:#dc2626; --ok:#0f766e;
    --bg-red:rgba(220,38,38,.10); --bg-amber:rgba(180,83,9,.11); --bg-ok:rgba(15,118,110,.11); --bg-blue:rgba(37,99,235,.10);
  }
  @media (prefers-color-scheme:dark) {
    :root:not([data-theme="light"]) {
      --bg:#0e1013; --surface:#15181e; --surface-2:#1b2028; --border:rgba(255,255,255,.09); --border-s:rgba(255,255,255,.20);
      --text:#e8ecf2; --muted:#939eb0; --subtle:#667085;
      --accent:#3ec4a5; --blue:#689bf2; --amber:#e6ac4e; --red:#e56b6f; --ok:#3ec4a5;
      --bg-red:rgba(229,107,111,.16); --bg-amber:rgba(230,172,78,.16); --bg-ok:rgba(62,196,165,.14); --bg-blue:rgba(104,155,242,.15);
    }
  }
  :root[data-theme="dark"] {
    --bg:#0e1013; --surface:#15181e; --surface-2:#1b2028; --border:rgba(255,255,255,.09); --border-s:rgba(255,255,255,.20);
    --text:#e8ecf2; --muted:#939eb0; --subtle:#667085;
    --accent:#3ec4a5; --blue:#689bf2; --amber:#e6ac4e; --red:#e56b6f; --ok:#3ec4a5;
    --bg-red:rgba(229,107,111,.16); --bg-amber:rgba(230,172,78,.16); --bg-ok:rgba(62,196,165,.14); --bg-blue:rgba(104,155,242,.15);
  }
  *{box-sizing:border-box;margin:0;padding:0}
  body{background:var(--bg);color:var(--text);font-family:-apple-system,BlinkMacSystemFont,"PingFang SC","SF Pro Text",sans-serif;font-size:13px;line-height:1.5}
  .wrap{max-width:1540px;margin:0 auto;padding:16px 20px 44px}
  .hd{display:flex;justify-content:space-between;align-items:flex-end;gap:14px;flex-wrap:wrap;padding-bottom:12px;border-bottom:1px solid var(--border)}
  .eyebrow{font-size:10.5px;font-weight:700;letter-spacing:.08em;color:var(--accent);text-transform:uppercase}
  h1{font-size:20px;font-weight:720;margin-top:2px;letter-spacing:-.01em}
  .sub{font-size:12px;color:var(--muted);margin-top:3px}
  .hd-right{display:flex;align-items:center;gap:8px;flex-wrap:wrap}
  .pill{font-size:11.5px;color:var(--muted);background:var(--surface);border:1px solid var(--border);border-radius:7px;padding:4px 10px}
  .pill strong{color:var(--text)}
  .btn{border:1px solid var(--border);background:var(--surface);color:var(--text);border-radius:7px;padding:4px 10px;font:inherit;font-size:12px;cursor:pointer;text-decoration:none;display:inline-flex;align-items:center;gap:5px}
  .btn:hover{border-color:var(--border-s)}
  .btn.primary{border-color:var(--accent);color:var(--accent)}

  .kpis{display:grid;grid-template-columns:repeat(5,minmax(140px,1fr));gap:10px;margin-top:14px}
  @media(max-width:900px){.kpis{grid-template-columns:repeat(2,1fr)}}
  .kpi{background:var(--surface);border:1px solid var(--border);border-radius:10px;padding:11px 14px;transition:border-color .15s,transform .1s}
  .kpi.clickable{cursor:pointer}
  .kpi.clickable:hover{border-color:var(--accent)}
  .kpi .lbl{font-size:11.5px;color:var(--muted);font-weight:500}
  .kpi .val{font-size:24px;font-weight:740;margin-top:2px;font-variant-numeric:tabular-nums}
  .kpi .hint{font-size:11px;color:var(--subtle);margin-top:2px}
  .kpi.danger .val{color:var(--red)}
  .kpi.ok .val{color:var(--ok)}
  .kpi.warn .val{color:var(--amber)}

  .shell{margin-top:14px;background:var(--surface);border:1px solid var(--border);border-radius:12px;overflow:hidden}
  .nav{display:flex;justify-content:space-between;align-items:center;gap:12px;padding:0 16px;background:var(--surface-2);border-bottom:1px solid var(--border);flex-wrap:wrap}
  .tabs{display:flex;gap:4px}
  .tabs button{position:relative;border:0;background:none;color:var(--muted);font:inherit;font-size:13px;font-weight:620;padding:11px 14px;cursor:pointer}
  .tabs button.active{color:var(--text)}
  .tabs button.active::after{content:"";position:absolute;left:10px;right:10px;bottom:0;border-bottom:2.5px solid var(--accent)}
  .tab-count{display:inline-block;margin-left:5px;padding:1px 6px;border-radius:99px;font-size:11px;background:var(--surface);border:1px solid var(--border);color:var(--muted);font-variant-numeric:tabular-nums}

  .toolbar{display:flex;justify-content:space-between;align-items:center;gap:10px;padding:10px 16px;border-bottom:1px solid var(--border);flex-wrap:wrap}
  .chips{display:flex;gap:6px;flex-wrap:wrap}
  .chip{border:1px solid var(--border);background:var(--bg);color:var(--muted);border-radius:99px;padding:4px 11px;font-size:12px;cursor:pointer;font-weight:550}
  .chip.active{background:var(--accent);border-color:var(--accent);color:#fff}
  .search{border:1px solid var(--border);background:var(--bg);color:var(--text);border-radius:8px;padding:5px 11px;font:inherit;font-size:12.5px;min-width:240px}
  .search:focus{outline:none;border-color:var(--accent)}

  .panel{display:none}
  .panel.active{display:block}
  .split{display:grid;grid-template-columns:1fr 340px;min-height:540px}
  @media(max-width:1080px){.split{grid-template-columns:1fr}}
  .table-wrap{overflow:auto;max-height:72vh}
  table{width:100%;border-collapse:collapse;font-size:12.5px}
  th{position:sticky;top:0;z-index:2;background:var(--surface-2);color:var(--muted);font-weight:650;font-size:11.5px;text-align:left;padding:8px 10px;border-bottom:1px solid var(--border);white-space:nowrap}
  td{padding:8px 10px;border-bottom:1px solid var(--border);vertical-align:middle}
  tr.row-click{cursor:pointer}
  tr.row-click:hover td{background:var(--surface-2)}
  tr.row-click.sel td{background:var(--bg-ok)}
  .pname{font-weight:650;color:var(--text)}
  .psub{font-size:11px;color:var(--muted);max-width:240px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}

  .badge{display:inline-flex;align-items:center;padding:2px 7px;border-radius:6px;font-size:11px;font-weight:620;white-space:nowrap}
  .b-red{background:var(--bg-red);color:var(--red)}
  .b-amber{background:var(--bg-amber);color:var(--amber)}
  .b-ok{background:var(--bg-ok);color:var(--ok)}
  .b-blue{background:var(--bg-blue);color:var(--blue)}
  .b-muted{background:var(--surface-2);color:var(--muted)}

  .wk-cell{text-align:center;font-variant-numeric:tabular-nums;border-radius:6px;padding:4px 6px;font-size:11.5px;font-weight:620;min-width:54px}
  .wk-0{background:var(--surface-2);color:var(--subtle)}
  .wk-mid{background:var(--bg-ok);color:var(--ok)}
  .wk-full{background:var(--bg-blue);color:var(--blue)}
  .wk-over{background:var(--bg-red);color:var(--red)}
  .wk-pend{outline:1.5px dashed var(--amber)}

  .drawer{border-left:1px solid var(--border);padding:14px 16px;background:var(--bg);overflow:auto;max-height:72vh}
  .drawer h3{font-size:15px;font-weight:700}
  .drawer .sec{margin-top:12px;padding-top:10px;border-top:1px solid var(--border)}
  .drawer .sec-t{font-size:11px;font-weight:700;text-transform:uppercase;color:var(--muted);letter-spacing:.05em;margin-bottom:6px}
  .tag-list{display:flex;gap:5px;flex-wrap:wrap;margin-top:6px}
  .slot-row{display:flex;justify-content:space-between;gap:8px;padding:5px 8px;background:var(--surface);border:1px solid var(--border);border-radius:7px;margin-bottom:5px;font-size:12px}

  .card-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(360px,1fr));gap:12px;padding:16px}
  .card{background:var(--bg);border:1px solid var(--border);border-radius:10px;padding:13px 15px;display:flex;flex-direction:column;gap:8px}
  .card-hd{display:flex;justify-content:space-between;align-items:flex-start;gap:10px}
  .card-title{font-size:14px;font-weight:680;line-height:1.35}
  .card-meta{font-size:11.5px;color:var(--muted);display:flex;gap:8px;flex-wrap:wrap}
  .card-body{font-size:12.5px;color:var(--text);line-height:1.55}
  .alerts{display:flex;flex-direction:column;gap:4px}
  .alert-line{font-size:11.5px;padding:4px 8px;border-radius:6px;background:var(--bg-amber);color:var(--amber)}
  .alert-line.warn{background:var(--bg-red);color:var(--red)}

  .health-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(280px,1fr));gap:14px;padding:16px}
  .bar-track{height:8px;border-radius:99px;background:var(--surface-2);overflow:hidden;margin-top:6px}
  .bar-fill{height:100%;background:var(--accent);border-radius:99px}
  .empty{padding:36px 20px;text-align:center;color:var(--muted);font-size:13px}
</style>
</head>
<body>
<div class="wrap">
  <header class="hd">
    <div>
      <div class="eyebrow">UnTread · Read-Only Knowledge &amp; Staffing View</div>
      <h1>知识底座、排期负载与决策台账</h1>
      <div class="sub" id="subLine">加载中…</div>
    </div>
    <div class="hd-right">
      <span class="pill" id="scopePill"></span>
      <span class="pill" id="snapPill"></span>
      <button class="btn" id="themeBtn" type="button">切换明暗</button>
    </div>
  </header>

  <section class="kpis" id="kpiBar"></section>

  <main class="shell">
    <div class="nav">
      <div class="tabs" id="mainTabs">
        <button class="active" data-tab="staffing" type="button">人员排期 <span class="tab-count" id="cntPeople">0</span></button>
        <button data-tab="projects" type="button">项目态势与本体 <span class="tab-count" id="cntProjects">0</span></button>
        <button data-tab="decisions" type="button">决策账本 <span class="tab-count" id="cntDecisions">0</span></button>
        <button data-tab="health" type="button">底座健康与图谱</button>
      </div>
    </div>

    <!-- Tab 1: Staffing -->
    <section class="panel active" id="panel-staffing">
      <div class="toolbar">
        <div class="chips" id="peopleChips">
          <button class="chip active" data-st="all" type="button">全部</button>
          <button class="chip" data-st="overloaded" type="button">本周过载</button>
          <button class="chip" data-st="idle" type="button">本周空闲</button>
          <button class="chip" data-st="on_leave" type="button">休假</button>
          <button class="chip" data-st="pool" type="button">仅排期池</button>
        </div>
        <input class="search" id="peopleSearch" type="search" placeholder="筛选姓名、组织、技能标签或项目…" />
      </div>
      <div class="split">
        <div class="table-wrap">
          <table>
            <thead id="peopleThead"></thead>
            <tbody id="peopleTbody"></tbody>
          </table>
        </div>
        <aside class="drawer" id="personDrawer">
          <div class="empty">点击左侧人员查看详细排期、角色锚点与档案。</div>
        </aside>
      </div>
    </section>

    <!-- Tab 2: Projects -->
    <section class="panel" id="panel-projects">
      <div class="toolbar">
        <div class="chips" id="projChips">
          <button class="chip active" data-pf="all" type="button">全部项目</button>
          <button class="chip" data-pf="active" type="button">本周有投入</button>
          <button class="chip" data-pf="alerts" type="button">含风险告警</button>
          <button class="chip" data-pf="ontology" type="button">含四泳道本体</button>
        </div>
        <input class="search" id="projSearch" type="search" placeholder="筛选项目名、编号、负责人或架构师…" />
      </div>
      <div class="table-wrap">
        <table>
          <thead>
            <tr>
              <th>项目 / 编号</th>
              <th>角色锚点</th>
              <th>本周人数</th>
              <th>本周 FTE（确认 / 审批中）</th>
              <th>未来人周</th>
              <th>告警与状态</th>
              <th>本体拓扑</th>
            </tr>
          </thead>
          <tbody id="projTbody"></tbody>
        </table>
      </div>
    </section>

    <!-- Tab 3: Decisions -->
    <section class="panel" id="panel-decisions">
      <div class="toolbar">
        <div class="chips" id="decChips">
          <button class="chip active" data-df="all" type="button">全部活跃</button>
          <button class="chip" data-df="due" type="button">已到期 / 7天内</button>
          <button class="chip" data-df="confirmed" type="button">Owner 已确认</button>
          <button class="chip" data-df="proposed" type="button">待确认提案</button>
          <button class="chip" data-df="conflict" type="button">含冲突提醒</button>
        </div>
        <input class="search" id="decSearch" type="search" placeholder="筛选决策主题、正文或实体…" />
      </div>
      <div class="card-grid" id="decGrid"></div>
    </section>

    <!-- Tab 4: Health & Graph -->
    <section class="panel" id="panel-health">
      <div class="health-grid" id="healthGrid"></div>
    </section>
  </main>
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

  // Theme toggle
  document.getElementById('themeBtn').addEventListener('click', () => {
    const cur = document.documentElement.getAttribute('data-theme');
    const prefersDark = window.matchMedia('(prefers-color-scheme: dark)').matches;
    const next = cur ? (cur === 'dark' ? 'light' : 'dark') : (prefersDark ? 'light' : 'dark');
    document.documentElement.setAttribute('data-theme', next);
  });

  // Header & KPIs
  document.getElementById('subLine').textContent =
    `生成于 ${D.generated_at} · 纯本地只读快照（OS 只读打开 SQLite，零外部网络请求）`;
  const sp = document.getElementById('scopePill');
  sp.appendChild(document.createTextNode('Scope: '));
  sp.appendChild(el('strong', '', D.scope));
  const snp = document.getElementById('snapPill');
  const okRun = D.staffing_status && D.staffing_status.latest_ok_run;
  snp.appendChild(document.createTextNode('排期基准: '));
  snp.appendChild(el('strong', '', okRun ? `${okRun.week0} (${okRun.source})` : '未导入'));

  document.getElementById('cntPeople').textContent = D.people.length;
  document.getElementById('cntProjects').textContent = D.projects.length;
  document.getElementById('cntDecisions').textContent = D.decisions.length;

  const st = D.staffing_status || {};
  const kpiItems = [
    { lbl: '排期池 / 在册人员', val: `${st.pool_count || 0} / ${st.roster_count || 0}`, hint: `知识库人物实体 ${D.health.total_people_entities}`, cls: '', tab: 'staffing', st: 'pool' },
    { lbl: '本周过载人员', val: st.overloaded_this_week || 0, hint: '>100% 或 >=3 项目并发锁', cls: (st.overloaded_this_week || 0) > 0 ? 'danger' : 'ok', tab: 'staffing', st: 'overloaded' },
    { lbl: '本周空闲人员', val: st.idle_this_week || 0, hint: `休假 ${st.on_leave_count || 0} 人`, cls: 'ok', tab: 'staffing', st: 'idle' },
    { lbl: '审批中排期预定', val: st.pending_bookings || 0, hint: `涉及项目 ${D.projects.length} 个`, cls: (st.pending_bookings || 0) > 0 ? 'warn' : '', tab: 'projects', pf: 'alerts' },
    { lbl: '活跃决策 / 知识原件', val: `${D.decisions.length} / ${D.overview.artifacts}`, hint: `${D.overview.entities} 实体 · ${D.overview.events} 事件`, cls: '', tab: 'decisions', df: 'due' },
  ];
  function switchTab(tabName) {
    document.querySelectorAll('#mainTabs button').forEach((b) => b.classList.toggle('active', b.dataset.tab === tabName));
    document.querySelectorAll('.panel').forEach((p) => p.classList.toggle('active', p.id === `panel-${tabName}`));
  }
  const kpiBar = document.getElementById('kpiBar');
  kpiItems.forEach((k) => {
    const c = el('div', `kpi clickable ${k.cls}`);
    c.appendChild(el('div', 'lbl', k.lbl));
    c.appendChild(el('div', 'val', k.val));
    c.appendChild(el('div', 'hint', k.hint));
    c.addEventListener('click', () => {
      switchTab(k.tab);
      if (k.st) {
        peopleFilter = k.st;
        document.querySelectorAll('#peopleChips .chip').forEach((x) => x.classList.toggle('active', x.dataset.st === k.st));
        renderPeople();
      }
      if (k.pf) {
        projFilter = k.pf;
        document.querySelectorAll('#projChips .chip').forEach((x) => x.classList.toggle('active', x.dataset.pf === k.pf));
        renderProjects();
      }
      if (k.df) {
        decFilter = k.df;
        document.querySelectorAll('#decChips .chip').forEach((x) => x.classList.toggle('active', x.dataset.df === k.df));
        renderDecisions();
      }
    });
    kpiBar.appendChild(c);
  });

  // Tab switching
  document.getElementById('mainTabs').addEventListener('click', (ev) => {
    const btn = ev.target.closest('button[data-tab]');
    if (!btn) return;
    switchTab(btn.dataset.tab);
  });

  // ---- Tab 1: Staffing ----
  // Prioritize staffed/pool members (overloaded -> high FTE -> idle -> on_leave) so the first screen
  // immediately surfaces the live 9-week load matrix instead of unstaffed contacts.
  const sortedPeople = [...D.people].sort((a, b) => {
    const sa = a.staffing, sb = b.staffing;
    const ha = sa ? 1 : 0, hb = sb ? 1 : 0;
    if (ha !== hb) return hb - ha;
    if (sa && sb) {
      const oa = sa.overloaded ? 1 : 0, ob = sb.overloaded ? 1 : 0;
      if (oa !== ob) return ob - oa;
      if (sa.this_week_pct !== sb.this_week_pct) return sb.this_week_pct - sa.this_week_pct;
      if (sa.over_weeks_count !== sb.over_weeks_count) return sb.over_weeks_count - sa.over_weeks_count;
      const ia = sa.idle ? 1 : 0, ib = sb.idle ? 1 : 0;
      if (ia !== ib) return ib - ia;
    }
    return (b.doc_count || 0) - (a.doc_count || 0) || a.name.localeCompare(b.name);
  });
  let peopleFilter = 'all';
  let peopleQuery = '';
  let selectedPersonId = null;

  const weeks = D.weeks || [];
  const pHead = document.getElementById('peopleThead');
  const htr = document.createElement('tr');
  ['人员 / 组织', '本周状态', ...weeks.map((w) => w.slice(5))].forEach((t) => htr.appendChild(el('th', '', t)));
  pHead.appendChild(htr);

  function renderPersonDrawer(p) {
    const box = document.getElementById('personDrawer');
    clear(box);
    if (!p) {
      box.appendChild(el('div', 'empty', '点击左侧人员查看详细排期、角色锚点与档案。'));
      return;
    }
    box.appendChild(el('h3', '', p.name));
    box.appendChild(el('div', 'sub', `${p.id}${p.orgs && p.orgs.length ? ' · ' + p.orgs.join(' / ') : ''}`));
    if (p.summary) box.appendChild(el('div', 'card-body', p.summary));

    const wp = p.work_profile;
    if (wp && wp.tags && wp.tags.length) {
      const sec = el('div', 'sec');
      sec.appendChild(el('div', 'sec-t', '技能与岗位标签'));
      const tl = el('div', 'tag-list');
      if (wp.role_title) tl.appendChild(el('span', 'badge b-blue', wp.role_title));
      wp.tags.forEach((t) => tl.appendChild(el('span', 'badge b-muted', t)));
      sec.appendChild(tl);
      box.appendChild(sec);
    }

    if (wp && wp.project_roles && wp.project_roles.length) {
      const sec = el('div', 'sec');
      sec.appendChild(el('div', 'sec-t', '项目角色锚点'));
      wp.project_roles.forEach((r) => {
        const row = el('div', 'slot-row');
        row.appendChild(el('span', '', r.project));
        row.appendChild(el('span', 'badge b-blue', r.role));
        sec.appendChild(row);
      });
      box.appendChild(sec);
    }

    const s = p.staffing;
    if (s) {
      const sec = el('div', 'sec');
      sec.appendChild(el('div', 'sec-t', `本周排期 (${s.week0}) · ${s.this_week_pct}% / ${s.concurrent_locks} 锁`));
      if (s.active_projects && s.active_projects.length) {
        s.active_projects.forEach((sl) => {
          const row = el('div', 'slot-row');
          row.appendChild(el('span', '', sl.project));
          row.appendChild(el('span', sl.status === 'pending' ? 'badge b-amber' : 'badge b-ok', `${sl.pct}% ${sl.status === 'pending' ? '审批中' : '已确认'}`));
          sec.appendChild(row);
        });
      } else {
        sec.appendChild(el('div', 'sub', s.on_leave ? '本周休假中' : '本周无排期预定（空闲）'));
      }
      box.appendChild(sec);
    }

    if (p.projects && p.projects.length) {
      const sec = el('div', 'sec');
      sec.appendChild(el('div', 'sec-t', `关联项目 (${p.projects.length}) · 文档 ${p.doc_count}`));
      const tl = el('div', 'tag-list');
      p.projects.slice(0, 12).forEach((pr) => tl.appendChild(el('span', 'badge b-muted', pr)));
      sec.appendChild(tl);
      box.appendChild(sec);
    }

    if (p.private_profile && D.scope === 'owner') {
      const pp = p.private_profile;
      const sec = el('div', 'sec');
      sec.appendChild(el('div', 'sec-t', 'Owner 私有沟通备注 (self/people.yaml)'));
      const lines = [
        pp.personality ? `性格：${pp.personality}` : null,
        pp.comm_style ? `沟通方式：${pp.comm_style}` : null,
        pp.taboos ? `忌讳：${pp.taboos}` : null,
        pp.notes ? `备注：${pp.notes}` : null,
      ].filter(Boolean);
      lines.forEach((ln) => sec.appendChild(el('div', 'sub', ln)));
      box.appendChild(sec);
    }
  }

  function renderPeople() {
    const tbody = document.getElementById('peopleTbody');
    clear(tbody);
    const q = peopleQuery.trim().toLowerCase();
    const list = sortedPeople.filter((p) => {
      const s = p.staffing;
      const wp = p.work_profile;
      if (peopleFilter === 'overloaded' && !(s && (s.overloaded || s.overloaded_any_week))) return false;
      if (peopleFilter === 'idle' && !(s && s.idle)) return false;
      if (peopleFilter === 'on_leave' && !((s && s.on_leave) || (wp && wp.employment_status === 'on_leave'))) return false;
      if (peopleFilter === 'pool' && !(wp && wp.in_pool)) return false;
      if (q) {
        const hay = [
          p.name, p.id, p.summary,
          ...(p.orgs || []), ...(p.projects || []), ...(p.aliases || []),
          ...((wp && wp.tags) || []),
        ].join(' ').toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    if (!list.length) {
      const tr = document.createElement('tr');
      const td = el('td', 'empty', '没有符合条件的人员');
      td.colSpan = 2 + weeks.length;
      tr.appendChild(td);
      tbody.appendChild(tr);
      return;
    }
    list.forEach((p) => {
      const tr = el('tr', `row-click${selectedPersonId === p.id ? ' sel' : ''}`);
      tr.addEventListener('click', () => {
        selectedPersonId = p.id;
        renderPeople();
        renderPersonDrawer(p);
      });
      const tdName = document.createElement('td');
      tdName.appendChild(el('div', 'pname', p.name));
      tdName.appendChild(el('div', 'psub', (p.orgs && p.orgs.length ? p.orgs.join('/') + ' · ' : '') + (p.summary || '')));
      tr.appendChild(tdName);

      const tdSt = document.createElement('td');
      const s = p.staffing;
      if (s && s.on_leave) tdSt.appendChild(el('span', 'badge b-amber', '休假'));
      else if (s && s.overloaded) tdSt.appendChild(el('span', 'badge b-red', `过载 ${s.this_week_pct}% (${s.concurrent_locks}锁)`));
      else if (s && s.idle) tdSt.appendChild(el('span', 'badge b-ok', '空闲 0%'));
      else if (s) tdSt.appendChild(el('span', 'badge b-blue', `${s.this_week_pct}% (${s.this_week_fte.toFixed(2)} FTE)`));
      else tdSt.appendChild(el('span', 'badge b-muted', '无排期'));
      tr.appendChild(tdSt);

      const wmap = new Map(((s && s.weeks) || []).map((w) => [w.week, w]));
      weeks.forEach((wk) => {
        const td = document.createElement('td');
        const w = wmap.get(wk);
        if (!w || w.total_pct === 0) {
          td.appendChild(el('div', 'wk-cell wk-0', '—'));
        } else {
          const cls = w.overloaded ? 'wk-over' : (w.total_pct >= 100 ? 'wk-full' : 'wk-mid');
          const cell = el('div', `wk-cell ${cls}${w.pending_pct > 0 ? ' wk-pend' : ''}`, `${w.total_pct}%`);
          const tip = (w.slots || []).map((sl) => `${sl.project} ${sl.pct}% (${sl.status === 'pending' ? '审批中' : '已确认'})`).join('\n');
          if (tip) cell.title = `${wk}\n${tip}`;
          td.appendChild(cell);
        }
        tr.appendChild(td);
      });
      tbody.appendChild(tr);
    });
  }

  document.getElementById('peopleChips').addEventListener('click', (ev) => {
    const c = ev.target.closest('.chip');
    if (!c) return;
    peopleFilter = c.dataset.st;
    document.querySelectorAll('#peopleChips .chip').forEach((x) => x.classList.toggle('active', x === c));
    renderPeople();
  });
  document.getElementById('peopleSearch').addEventListener('input', (ev) => {
    peopleQuery = ev.target.value || '';
    renderPeople();
  });

  // ---- Tab 2: Projects ----
  let projFilter = 'all';
  let projQuery = '';
  function renderProjects() {
    const tbody = document.getElementById('projTbody');
    clear(tbody);
    const q = projQuery.trim().toLowerCase();
    const list = D.projects.filter((pr) => {
      if (projFilter === 'active' && pr.now_total_fte <= 0) return false;
      if (projFilter === 'alerts' && !(pr.alerts && pr.alerts.length)) return false;
      if (projFilter === 'ontology' && !pr.ontology_href) return false;
      if (q) {
        const hay = [pr.name, pr.code || '', pr.owner || '', pr.architect || '', pr.backup || '', pr.summary || ''].join(' ').toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    if (!list.length) {
      const tr = document.createElement('tr');
      const td = el('td', 'empty', '没有符合条件的项目');
      td.colSpan = 7;
      tr.appendChild(td);
      tbody.appendChild(tr);
      return;
    }
    list.forEach((pr) => {
      const tr = document.createElement('tr');
      const td1 = document.createElement('td');
      td1.appendChild(el('div', 'pname', pr.name));
      td1.appendChild(el('div', 'psub', [pr.code, pr.entity_id, pr.summary].filter(Boolean).join(' · ')));
      tr.appendChild(td1);

      const td2 = document.createElement('td');
      const roles = [
        pr.owner ? `Owner: ${pr.owner}` : null,
        pr.architect ? `Arch: ${pr.architect}` : null,
        pr.backup ? `Backup: ${pr.backup}` : null,
      ].filter(Boolean);
      td2.textContent = roles.join(' · ') || '—';
      tr.appendChild(td2);

      tr.appendChild(el('td', '', pr.now_people > 0 ? `${pr.now_people} 人` : '—'));

      const tdFte = document.createElement('td');
      if (pr.now_total_fte > 0) {
        tdFte.appendChild(el('span', 'badge b-blue', `${pr.now_confirmed_fte.toFixed(2)}`));
        if (pr.now_pending_fte > 0) {
          tdFte.appendChild(document.createTextNode(' + '));
          tdFte.appendChild(el('span', 'badge b-amber', `${pr.now_pending_fte.toFixed(2)} 审`));
        }
      } else {
        tdFte.textContent = '—';
      }
      tr.appendChild(tdFte);

      tr.appendChild(el('td', '', (pr.ahead_confirmed_pw > 0 || pr.ahead_pending_pw > 0)
        ? `${pr.ahead_confirmed_pw.toFixed(1)} pw` + (pr.ahead_pending_pw > 0 ? ` (+${pr.ahead_pending_pw.toFixed(1)} 审)` : '')
        : '—'));

      const tdAl = document.createElement('td');
      if (pr.alerts && pr.alerts.length) {
        const wrap = el('div', 'alerts');
        pr.alerts.forEach((a) => wrap.appendChild(el('div', `alert-line ${a.severity === 'warn' ? 'warn' : ''}`, a.detail)));
        tdAl.appendChild(wrap);
      } else {
        tdAl.appendChild(el('span', 'badge b-ok', '正常'));
      }
      tr.appendChild(tdAl);

      const tdLink = document.createElement('td');
      if (pr.ontology_href) {
        const a = el('a', 'btn primary', '四泳道本体 →');
        a.href = pr.ontology_href;
        tdLink.appendChild(a);
      } else {
        tdLink.appendChild(el('span', 'badge b-muted', '未映射本体'));
      }
      tr.appendChild(tdLink);
      tbody.appendChild(tr);
    });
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

  // ---- Tab 3: Decisions ----
  let decFilter = 'all';
  let decQuery = '';
  const todayMs = Date.parse(D.today + 'T00:00:00Z');
  function dueDeltaDays(revisitAt) {
    if (!revisitAt) return null;
    const ms = Date.parse(revisitAt.slice(0, 10) + 'T00:00:00Z');
    if (Number.isNaN(ms)) return null;
    return Math.round((ms - todayMs) / 86400000);
  }
  function renderDecisions() {
    const grid = document.getElementById('decGrid');
    clear(grid);
    const q = decQuery.trim().toLowerCase();
    const list = D.decisions.filter((item) => {
      const d = item.decision || {};
      const dd = dueDeltaDays(d.revisit_at);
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
      const d = item.decision || {};
      const card = el('article', 'card');
      const hd = el('div', 'card-hd');
      hd.appendChild(el('div', 'card-title', d.topic || d.decision_key));
      const bwrap = el('div', 'chips');
      bwrap.appendChild(el('span', d.trust === 'owner_confirmed' ? 'badge b-ok' : 'badge b-amber',
        d.trust === 'owner_confirmed' ? 'Owner确认' : '待确认'));
      const dd = dueDeltaDays(d.revisit_at);
      if (dd !== null) {
        const cls = dd < 0 ? 'b-red' : (dd <= 7 ? 'b-amber' : 'b-muted');
        const label = dd < 0 ? `超期 ${-dd} 天 (${d.revisit_at.slice(0,10)})` : `复查 ${d.revisit_at.slice(0,10)}`;
        bwrap.appendChild(el('span', `badge ${cls}`, label));
      }
      hd.appendChild(bwrap);
      card.appendChild(hd);

      card.appendChild(el('div', 'card-body', d.decision_text || ''));
      if (d.expected_outcome) {
        card.appendChild(el('div', 'sub', `预期验证：${d.expected_outcome}`));
      }
      const meta = el('div', 'card-meta');
      meta.appendChild(el('span', '', `Key: ${d.decision_key}`));
      if (d.entity_id) meta.appendChild(el('span', '', `实体: ${d.entity_id}`));
      meta.appendChild(el('span', '', `状态: ${d.status}`));
      card.appendChild(meta);

      if (item.conflict_warnings && item.conflict_warnings.length) {
        const al = el('div', 'alerts');
        item.conflict_warnings.forEach((w) => al.appendChild(el('div', 'alert-line warn', `冲突提醒：与 ${w.conflicting_topic} (${w.reason})`)));
        card.appendChild(al);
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

  // ---- Tab 4: Health & Graph ----
  const hg = document.getElementById('healthGrid');
  const h1 = el('div', 'card');
  h1.appendChild(el('div', 'card-title', '知识库体量（OS 只读统计）'));
  [
    `规范原件（Artifacts）：${D.overview.artifacts}`,
    `检索分片（Chunks）：${D.overview.chunks}`,
    `本体实体（Entities）：${D.overview.entities}`,
    `事件账本（Events）：${D.overview.events}`,
    `语义主张（Claims）：${D.overview.claims}`,
  ].forEach((t) => h1.appendChild(el('div', 'card-body', t)));
  hg.appendChild(h1);

  const h2 = el('div', 'card');
  const enrichedPct = D.health.total_people_entities > 0
    ? Math.round((1 - D.health.placeholder_people_entities / D.health.total_people_entities) * 100)
    : 0;
  const mappedPct = D.health.total_staffing_projects > 0
    ? Math.round((D.health.mapped_staffing_projects / D.health.total_staffing_projects) * 100)
    : 0;
  h2.appendChild(el('div', 'card-title', 'People 与 Staffing 质量指标'));
  h2.appendChild(el('div', 'card-body', `非空壳人物实体占比：${enrichedPct}%（空壳 ${D.health.placeholder_people_entities} / ${D.health.total_people_entities}）`));
  const t1 = el('div', 'bar-track');
  const f1 = el('div', 'bar-fill'); f1.style.width = `${enrichedPct}%`; t1.appendChild(f1); h2.appendChild(t1);
  h2.appendChild(el('div', 'card-body', `排期项目精确映射率：${mappedPct}%（${D.health.mapped_staffing_projects} / ${D.health.total_staffing_projects}）`));
  const t2 = el('div', 'bar-track');
  const f2 = el('div', 'bar-fill'); f2.style.width = `${mappedPct}%`; t2.appendChild(f2); h2.appendChild(t2);
  if (st.latest_error_run) {
    h2.appendChild(el('div', 'alert-line warn', `最近一次 fail-closed 拒绝：${st.latest_error_run.error} (${st.latest_error_run.created_at})`));
  }
  hg.appendChild(h2);

  const h3 = el('div', 'card');
  h3.appendChild(el('div', 'card-title', '全局宏观图谱与单项目钻取'));
  h3.appendChild(el('div', 'card-body', `本轮已同时生成 ${D.projects.filter((p) => p.ontology_href).length} 份单项目四泳道本体拓扑页（可在「项目态势与本体」Tab 中直接下钻）。`));
  if (D.has_macro_constellation) {
    const a = el('a', 'btn primary', '打开宏观关系星图 (macro-constellation.html) →');
    a.href = 'macro-constellation.html';
    h3.appendChild(a);
  } else {
    h3.appendChild(el('div', 'sub', D.scope === 'owner' ? '未检测到 briefs/macro-constellation.html。' : 'WorkOnly 隔离模式下不附带全局宏观星图。'));
  }
  hg.appendChild(h3);

  renderPeople();
  renderProjects();
  renderDecisions();
  if (sortedPeople.length) {
    selectedPersonId = sortedPeople[0].id;
    renderPeople();
    renderPersonDrawer(sortedPeople[0]);
  }
})();
</script>
</body>
</html>
"##;
