//! Native per-project 4-swimlane ontology + source-artifact HTML view rendered directly from
//! `ut-kb.sqlite` (read-only) for UnTread client Project Home (`ProjectViewEntry` id `kb-ontology`).
//!
//! Because `/api/v1` is strictly authenticated to the owner's devices, owner-private person notes
//! from `$UT_HOME/agent-home/self/people.yaml` may be shown in the person inspector here without
//! ever touching `ut-kb.sqlite` work tables.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};
use ut_kb::ReadPool;

use super::person_profiles::{load_owner_profiles, match_profile};

pub const KB_ONTOLOGY_VIEW_ID: &str = "kb-ontology";
pub const KB_ONTOLOGY_VIEW_TITLE: &str = "项目本体拓扑 · 关系 / 风险 / 干系人 / 原件";

const DOC_NOISE_RELS: &[&str] = &[
    "links_to",
    "same_family",
    "duplicate_of",
    "superseded_by",
    "same_source_export",
    "has_artifact",
    "contains",
    "links_repo",
    "authored_by",
];

const INTERNAL_ORG_HINTS: &[&str] = &[
    "westwell",
    "西井",
    "数智研发",
    "研究院",
    "sstudiobot",
    "untread",
    "sizes",
    "reewell",
    "团队",
    "研发中心",
    "事业部",
    "技术中心",
    "产研",
    "pmo",
    "psirt",
    "datai",
];

#[derive(Debug, Clone)]
struct EntRow {
    id: String,
    kind: String,
    domain: String,
    name: String,
    summary: String,
    aliases: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct EdgePayload {
    src: String,
    dst: String,
    rel: String,
    confidence: String,
    role: String,
    quote: String,
    ev_title: String,
    ev_kind: String,
}

#[derive(Debug, Clone, Serialize)]
struct ArtifactPayload {
    id: String,
    kind: String,
    title: String,
    summary: String,
    uri: String,
    date: String,
}

/// Returns true if `kb_db` has at least one matching entity or canonical work artifact for this project.
pub fn has_project_ontology(
    kb_db: &Path,
    project_id: &str,
    project_name: &str,
    aliases: &[String],
) -> bool {
    let Ok(pool) = ReadPool::open(kb_db) else {
        return false;
    };
    let Ok(conn) = pool.connection() else {
        return false;
    };
    let roots = find_project_roots(&conn, project_id, project_name, aliases);
    !roots.is_empty()
}

/// Renders a self-contained, interactive 4-swimlane project ontology + source artifacts HTML document.
pub fn render_project_ontology_html(
    home: Option<&Path>,
    kb_db: &Path,
    project_id: &str,
    project_name: &str,
    project_summary: Option<&str>,
    aliases: &[String],
) -> Result<String, String> {
    let pool = ReadPool::open(kb_db).map_err(|e| format!("opening KB: {e}"))?;
    let conn = pool
        .connection()
        .map_err(|e| format!("connecting KB: {e}"))?;

    let roots = find_project_roots(&conn, project_id, project_name, aliases);
    if roots.is_empty() {
        return Err("该项目在知识库中尚未建立本体实体，可先运行项目巡检或 KB 同步".into());
    }
    let root_set: HashSet<String> = roots.iter().cloned().collect();
    let entities = load_non_private_entities(&conn)?;
    let art_titles = load_non_private_artifact_titles(&conn)?;
    let all_edges = load_semantic_edges(&conn, &entities, &art_titles)?;

    let mut adj: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, e) in all_edges.iter().enumerate() {
        adj.entry(e.src.clone()).or_default().push(idx);
        adj.entry(e.dst.clone()).or_default().push(idx);
    }

    let sibling_projects: HashSet<String> = entities
        .values()
        .filter(|e| matches!(e.kind.as_str(), "project" | "program") && !root_set.contains(&e.id))
        .map(|e| e.id.clone())
        .collect();

    // 1. 1-hop neighborhood of THIS project's roots (excluding sibling projects).
    let mut hop1: HashSet<String> = root_set.clone();
    let mut scoped_idxs: HashSet<usize> = HashSet::new();
    let mut owned_ws: HashSet<String> = HashSet::new();
    for r in &roots {
        if let Some(idxs) = adj.get(r) {
            for &idx in idxs {
                let e = &all_edges[idx];
                let other = if e.src == *r { &e.dst } else { &e.src };
                if sibling_projects.contains(other) {
                    continue;
                }
                if let Some(oe) = entities.get(other)
                    && oe.kind == "org"
                    && !root_set.contains(other)
                    && !is_internal_org(oe)
                    && !matches!(
                        e.rel.as_str(),
                        "client_of"
                            | "partner_of"
                            | "competes_with"
                            | "belongs_to"
                            | "owns_project"
                            | "owns_workstream"
                            | "participates_in"
                            | "role_in"
                    )
                {
                    continue;
                }
                hop1.insert(other.clone());
                scoped_idxs.insert(idx);
                if entities
                    .get(other)
                    .is_some_and(|oe| oe.kind == "workstream")
                    || (root_set.contains(other) && other != &roots[0])
                {
                    owned_ws.insert(other.clone());
                }
            }
        }
    }

    // 2. 2-hop expansion ONLY through owned workstreams and direct deliverables.
    let owned_delivs: HashSet<String> = hop1
        .iter()
        .filter(|id| entities.get(*id).is_some_and(|e| e.kind == "deliverable"))
        .cloned()
        .collect();
    let mut all_nodes = hop1.clone();
    for seed in owned_ws.iter().chain(owned_delivs.iter()) {
        if let Some(idxs) = adj.get(seed) {
            for &idx in idxs {
                let e = &all_edges[idx];
                let other = if e.src == *seed { &e.dst } else { &e.src };
                if sibling_projects.contains(other)
                    || matches!(other.as_str(), "ent:westwell" | "ent:archive-legacy")
                    || entities.get(other).is_some_and(|oe| oe.kind == "repo")
                {
                    if all_nodes.contains(&e.src) && all_nodes.contains(&e.dst) {
                        scoped_idxs.insert(idx);
                    }
                    continue;
                }
                if owned_delivs.contains(seed)
                    && !entities.get(other).is_some_and(|oe| {
                        matches!(oe.kind.as_str(), "tension" | "person" | "deliverable")
                    })
                {
                    continue;
                }
                if matches!(
                    e.rel.as_str(),
                    "blocks"
                        | "conflicts_with"
                        | "mitigates"
                        | "affects"
                        | "delivers"
                        | "role_in"
                        | "owns_workstream"
                ) {
                    all_nodes.insert(other.clone());
                    scoped_idxs.insert(idx);
                }
            }
        }
    }
    for nid in all_nodes.clone() {
        if let Some(idxs) = adj.get(&nid) {
            for &idx in idxs {
                let e = &all_edges[idx];
                if all_nodes.contains(&e.src) && all_nodes.contains(&e.dst) {
                    scoped_idxs.insert(idx);
                }
            }
        }
    }

    // Person -> orgs map for internal vs external classification.
    let mut person_orgs: HashMap<String, Vec<String>> = HashMap::new();
    for e in &all_edges {
        if e.rel == "belongs_to"
            && entities.get(&e.src).is_some_and(|s| s.kind == "person")
            && entities.get(&e.dst).is_some_and(|d| d.kind == "org")
        {
            person_orgs
                .entry(e.src.clone())
                .or_default()
                .push(e.dst.clone());
        }
    }

    let mut local_deg: HashMap<String, usize> = HashMap::new();
    let mut hi_deg: HashMap<String, usize> = HashMap::new();
    let mut roles: HashMap<String, String> = HashMap::new();
    let mut blocked_by: HashMap<String, Vec<String>> = HashMap::new();
    let mut blocks_targets: HashMap<String, Vec<String>> = HashMap::new();
    let mut mitigated_by: HashMap<String, Vec<String>> = HashMap::new();
    let owned_targets: HashSet<&String> = root_set
        .iter()
        .chain(owned_ws.iter())
        .chain(owned_delivs.iter())
        .collect();

    for &idx in &scoped_idxs {
        let e = &all_edges[idx];
        *local_deg.entry(e.src.clone()).or_default() += 1;
        *local_deg.entry(e.dst.clone()).or_default() += 1;
        if matches!(
            e.rel.as_str(),
            "blocks"
                | "conflicts_with"
                | "mitigates"
                | "delivers"
                | "role_in"
                | "owns_workstream"
                | "client_of"
                | "partner_of"
        ) {
            *hi_deg.entry(e.src.clone()).or_default() += 1;
            *hi_deg.entry(e.dst.clone()).or_default() += 1;
        }
        if matches!(e.rel.as_str(), "role_in" | "participates_in")
            && !e.role.is_empty()
            && owned_targets.contains(&e.dst)
            && (!roles.contains_key(&e.src) || e.rel == "role_in")
        {
            roles.insert(e.src.clone(), e.role.clone());
        }
        if matches!(e.rel.as_str(), "blocks" | "affects" | "conflicts_with")
            && entities.get(&e.src).is_some_and(|s| s.kind == "tension")
        {
            blocked_by
                .entry(e.dst.clone())
                .or_default()
                .push(e.src.clone());
            blocks_targets
                .entry(e.src.clone())
                .or_default()
                .push(e.dst.clone());
        }
        if e.rel == "mitigates" {
            mitigated_by
                .entry(e.dst.clone())
                .or_default()
                .push(e.src.clone());
        }
    }

    let salience = |id: &str| -> usize {
        let direct = adj.get(id).is_some_and(|v| {
            v.iter().any(|i| {
                scoped_idxs.contains(i)
                    && (root_set.contains(&all_edges[*i].src)
                        || root_set.contains(&all_edges[*i].dst))
            })
        });
        (if direct { 6 } else { 0 })
            + hi_deg.get(id).copied().unwrap_or(0) * 4
            + local_deg.get(id).copied().unwrap_or(0)
    };

    let mut ext_orgs = Vec::new();
    let mut int_orgs = Vec::new();
    let mut workstreams = Vec::new();
    let mut tensions = Vec::new();
    let mut deliverables = Vec::new();
    let mut ext_people = Vec::new();
    let mut int_people = Vec::new();

    for id in &all_nodes {
        let Some(ent) = entities.get(id) else {
            continue;
        };
        if root_set.contains(id) && matches!(ent.kind.as_str(), "project" | "program") {
            if id != &roots[0] && roots.len() > 1 {
                workstreams.push(id.clone());
            }
            continue;
        }
        match ent.kind.as_str() {
            "org" => {
                if is_internal_org(ent) {
                    int_orgs.push(id.clone());
                } else {
                    ext_orgs.push(id.clone());
                }
            }
            "workstream" => workstreams.push(id.clone()),
            "tension" => tensions.push(id.clone()),
            "deliverable" => deliverables.push(id.clone()),
            "person" => {
                if is_internal_person(ent, &person_orgs, &entities) {
                    int_people.push(id.clone());
                } else {
                    ext_people.push(id.clone());
                }
            }
            _ => {}
        }
    }

    ext_orgs.sort_by(|a, b| {
        root_set
            .contains(b)
            .cmp(&root_set.contains(a))
            .then_with(|| salience(b).cmp(&salience(a)))
    });
    int_orgs.sort_by(|a, b| {
        (b == "ent:westwell")
            .cmp(&(a == "ent:westwell"))
            .then_with(|| salience(b).cmp(&salience(a)))
    });
    workstreams.sort_by_key(|a| std::cmp::Reverse(salience(a)));
    tensions.sort_by(|a, b| {
        (blocks_targets.get(b).map_or(0, Vec::len) * 5 + salience(b))
            .cmp(&(blocks_targets.get(a).map_or(0, Vec::len) * 5 + salience(a)))
    });
    deliverables.sort_by(|a, b| {
        (blocked_by.get(b).map_or(0, Vec::len) * 4 + salience(b))
            .cmp(&(blocked_by.get(a).map_or(0, Vec::len) * 4 + salience(a)))
    });
    ext_people.sort_by(|a, b| {
        (usize::from(roles.contains_key(b)) * 3 + salience(b))
            .cmp(&(usize::from(roles.contains_key(a)) * 3 + salience(a)))
    });
    int_people.sort_by(|a, b| {
        (b == "ent:person:owner")
            .cmp(&(a == "ent:person:owner"))
            .then_with(|| {
                (usize::from(roles.contains_key(b)) * 3 + salience(b))
                    .cmp(&(usize::from(roles.contains_key(a)) * 3 + salience(a)))
            })
    });
    if int_orgs.is_empty() && entities.contains_key("ent:westwell") && !int_people.is_empty() {
        int_orgs.push("ent:westwell".into());
    }

    // Load Owner-only private person profiles (birth/Bazi/personality/comm_style).
    let owner_profiles = home.map(load_owner_profiles).unwrap_or_default();

    // Load canonical non-private project artifacts for the Artifacts tab!
    let project_artifacts = load_project_artifacts(
        &conn,
        project_id,
        &roots,
        &owned_ws,
        &scoped_idxs,
        &all_edges,
    )?;

    let pack_node = |id: &str| -> Value {
        let Some(ent) = entities.get(id) else {
            return Value::Null;
        };
        let targets: Vec<&str> = blocks_targets
            .get(id)
            .map(|v| {
                let mut seen = HashSet::new();
                v.iter()
                    .filter(|t| seen.insert((*t).as_str()))
                    .filter_map(|t| entities.get(t).map(|e| e.name.as_str()))
                    .take(2)
                    .collect()
            })
            .unwrap_or_default();
        let mits: Vec<&str> = mitigated_by
            .get(id)
            .map(|v| {
                v.iter()
                    .filter_map(|m| entities.get(m).map(|e| e.name.as_str()))
                    .take(1)
                    .collect()
            })
            .unwrap_or_default();
        let org = person_orgs
            .get(id)
            .and_then(|v| v.first())
            .and_then(|oid| entities.get(oid))
            .map(|e| e.name.as_str())
            .unwrap_or("");
        let blocker_cnt = blocked_by
            .get(id)
            .map(|v| v.iter().collect::<HashSet<_>>().len())
            .unwrap_or(0);
        let private_profile = if ent.kind == "person" {
            match_profile(&owner_profiles, &ent.id, &ent.name, &ent.aliases)
                .and_then(|p| serde_json::to_value(p).ok())
        } else {
            None
        };
        json!({
            "id": ent.id,
            "kind": ent.kind,
            "domain": ent.domain,
            "name": ent.name,
            "summary": ent.summary,
            "aliases": ent.aliases,
            "role": roles.get(id).cloned().unwrap_or_default(),
            "org": org,
            "targets": targets,
            "mitigated": mits,
            "blocker_cnt": blocker_cnt,
            "private_profile": private_profile,
        })
    };

    let mut entity_map = serde_json::Map::new();
    for id in &all_nodes {
        let v = pack_node(id);
        if !v.is_null() {
            entity_map.insert(id.clone(), v);
        }
    }
    let edges_payload: Vec<&EdgePayload> = scoped_idxs.iter().map(|&i| &all_edges[i]).collect();

    let payload = json!({
        "project": {
            "id": project_id,
            "root_id": roots[0],
            "roots_count": roots.len(),
            "name": project_name,
            "summary": project_summary.unwrap_or(""),
        },
        "counts": {
            "nodes": all_nodes.len(),
            "edges": edges_payload.len(),
            "workstreams": workstreams.len(),
            "tensions": tensions.len(),
            "deliverables": deliverables.len(),
            "ext_orgs": ext_orgs.len(),
            "ext_people": ext_people.len(),
            "int_people": int_people.len(),
            "artifacts": project_artifacts.len(),
        },
        "lanes": {
            "ext_orgs": ext_orgs.iter().take(4).cloned().collect::<Vec<_>>(),
            "ext_people": ext_people.iter().take(8).cloned().collect::<Vec<_>>(),
            "workstreams": workstreams.iter().take(4).cloned().collect::<Vec<_>>(),
            "tensions": tensions.iter().take(6).cloned().collect::<Vec<_>>(),
            "int_orgs": int_orgs.iter().take(2).cloned().collect::<Vec<_>>(),
            "int_people": int_people.iter().take(10).cloned().collect::<Vec<_>>(),
            "deliverables": deliverables.iter().take(8).cloned().collect::<Vec<_>>(),
        },
        "entities": entity_map,
        "edges": edges_payload,
        "artifacts": project_artifacts,
    });

    let serialized = serde_json::to_string(&payload)
        .map_err(|e| format!("serialize ontology payload: {e}"))?
        .replace("</", "<\\/");
    Ok(PROJECT_ONTOLOGY_HTML_TEMPLATE.replace("__PAYLOAD__", &serialized))
}

fn find_project_roots(
    conn: &Connection,
    project_id: &str,
    project_name: &str,
    aliases: &[String],
) -> Vec<String> {
    let raw_slug = project_id
        .strip_prefix("proj_")
        .unwrap_or(project_id)
        .trim()
        .to_ascii_lowercase();
    let base_slug = raw_slug.strip_suffix("-v2").unwrap_or(&raw_slug).to_owned();
    let name_lower = project_name.trim().to_lowercase();
    let alias_lowers: Vec<String> = aliases
        .iter()
        .map(|a| a.trim().to_lowercase())
        .filter(|a| a.chars().count() >= 3)
        .collect();

    let Ok(mut stmt) = conn.prepare(
        "SELECT id, kind, name FROM entities
         WHERE kind IN ('project','program','org')
           AND domain NOT IN ('study:personal', 'self')
           AND domain NOT LIKE 'personal:%'
           AND domain NOT LIKE 'study:%'",
    ) else {
        return Vec::new();
    };
    let mut matches: Vec<(u8, String)> = Vec::new();
    if let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    }) {
        for row in rows.flatten() {
            let (id, kind, name) = row;
            let id_l = id.to_ascii_lowercase();
            let nl = name.trim().to_lowercase();
            let rank = if id_l == format!("ent:proj:{raw_slug}") {
                Some(0)
            } else if id_l == format!("ent:{raw_slug}")
                || (!name_lower.is_empty() && nl == name_lower)
            {
                Some(1)
            } else if base_slug.len() >= 3
                && (id_l == format!("ent:proj:{base_slug}")
                    || id_l == format!("ent:{base_slug}")
                    || id_l.starts_with(&format!("ent:proj:{base_slug}-")))
            {
                Some(2)
            } else if kind == "project" && alias_lowers.contains(&nl) {
                Some(3)
            } else {
                None
            };
            if let Some(r) = rank {
                matches.push((r, id));
            }
        }
    }
    matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut out = Vec::new();
    for (_, id) in matches {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn load_non_private_entities(conn: &Connection) -> Result<HashMap<String, EntRow>, String> {
    let summary_sql = ut_kb::curation::entity_summary_sql("e");
    let noise_sql = ut_kb::curation::entity_noise_sql("e");
    let mut stmt = conn
        .prepare(&format!(
            "SELECT e.id, e.kind, e.domain, e.name, {summary_sql}, e.aliases_json FROM entities e
             WHERE e.domain NOT IN ('study:personal', 'self')
               AND e.domain NOT LIKE 'personal:%'
               AND e.domain NOT LIKE 'study:%'
               AND NOT {noise_sql}"
        ))
        .map_err(|e| e.to_string())?;
    let mut map = HashMap::new();
    let rows = stmt
        .query_map([], |r| {
            let aliases_json: String = r.get(5)?;
            let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
            Ok(EntRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                domain: r.get(2)?,
                name: r.get(3)?,
                summary: r.get::<_, String>(4)?.trim().to_owned(),
                aliases: aliases.into_iter().take(6).collect(),
            })
        })
        .map_err(|e| e.to_string())?;
    for row in rows.flatten() {
        map.insert(row.id.clone(), row);
    }
    Ok(map)
}

fn load_non_private_artifact_titles(
    conn: &Connection,
) -> Result<HashMap<String, (String, String)>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, title, kind FROM artifacts
             WHERE sensitivity != 'private_self' AND kind != 'feishu_dm'
               AND domain NOT LIKE 'study:%' AND domain NOT LIKE 'personal:%'",
        )
        .map_err(|e| e.to_string())?;
    let mut map = HashMap::new();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, String>(1)?, r.get::<_, String>(2)?),
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in rows.flatten() {
        map.insert(row.0, row.1);
    }
    Ok(map)
}

fn load_semantic_edges(
    conn: &Connection,
    entities: &HashMap<String, EntRow>,
    art_titles: &HashMap<String, (String, String)>,
) -> Result<Vec<EdgePayload>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT src, dst, rel, confidence, evidence_artifact, evidence_quote, meta_json
             FROM relations WHERE src LIKE 'ent:%' AND dst LIKE 'ent:%'",
        )
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3).unwrap_or_else(|_| "observed".into()),
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5).unwrap_or_default(),
                r.get::<_, String>(6).unwrap_or_else(|_| "{}".into()),
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in rows.flatten() {
        let (src, dst, rel, confidence, ev_art, quote, meta_json) = row;
        if DOC_NOISE_RELS.contains(&rel.as_str())
            || ut_kb::policy::is_private_relation(&rel, &meta_json)
            || !entities.contains_key(&src)
            || !entities.contains_key(&dst)
        {
            continue;
        }
        let (ev_title, ev_kind) = match ev_art.as_deref().filter(|s| !s.is_empty()) {
            Some(aid) => match art_titles.get(aid) {
                Some((t, k)) => (t.clone(), k.clone()),
                None => continue, // private/excluded evidence artifact
            },
            None => (String::new(), String::new()),
        };
        let role = serde_json::from_str::<Value>(&meta_json)
            .ok()
            .and_then(|v| v.get("role").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
        out.push(EdgePayload {
            src,
            dst,
            rel,
            confidence,
            role: role.chars().take(48).collect(),
            quote: quote.chars().take(180).collect(),
            ev_title,
            ev_kind,
        });
    }
    Ok(out)
}

fn load_project_artifacts(
    conn: &Connection,
    project_id: &str,
    roots: &[String],
    owned_ws: &HashSet<String>,
    scoped_idxs: &HashSet<usize>,
    all_edges: &[EdgePayload],
) -> Result<Vec<ArtifactPayload>, String> {
    let raw_slug = project_id
        .strip_prefix("proj_")
        .unwrap_or(project_id)
        .trim()
        .to_ascii_lowercase();
    let domain_target = format!("work:project:{raw_slug}");
    let target_eids: HashSet<&str> = roots
        .iter()
        .chain(owned_ws.iter())
        .map(String::as_str)
        .collect();
    let cited_titles: HashSet<&str> = scoped_idxs
        .iter()
        .map(|&i| all_edges[i].ev_title.as_str())
        .filter(|t| !t.is_empty())
        .collect();

    let mut stmt = conn
        .prepare(
            "SELECT id, kind, title, summary, uri, mtime, entity_id, domain
             FROM artifacts
             WHERE lifecycle = 'canonical'
               AND sensitivity != 'private_self'
               AND kind != 'feishu_dm'
               AND domain NOT LIKE 'study:%'
               AND domain NOT LIKE 'personal:%'
               AND domain != 'self'
             ORDER BY mtime DESC",
        )
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, String>(7)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in rows.flatten() {
        let (id, kind, title, summary, uri, mtime, eid, domain) = row;
        let matches = domain == domain_target
            || eid.as_deref().is_some_and(|e| target_eids.contains(e))
            || cited_titles.contains(title.as_str());
        if !matches {
            continue;
        }
        out.push(ArtifactPayload {
            id,
            kind,
            title,
            summary: summary.trim().chars().take(180).collect(),
            uri,
            date: format_date(mtime),
        });
        if out.len() >= 180 {
            break;
        }
    }
    Ok(out)
}

fn is_internal_org(ent: &EntRow) -> bool {
    if ent.id == "ent:westwell" {
        return true;
    }
    let blob = format!("{} {} {}", ent.id, ent.name, ent.aliases.join(" ")).to_lowercase();
    INTERNAL_ORG_HINTS.iter().any(|h| blob.contains(h))
}

fn is_internal_person(
    ent: &EntRow,
    person_orgs: &HashMap<String, Vec<String>>,
    entities: &HashMap<String, EntRow>,
) -> bool {
    if ent.id == "ent:person:owner" {
        return true;
    }
    if let Some(orgs) = person_orgs.get(&ent.id)
        && !orgs.is_empty()
    {
        return orgs
            .iter()
            .filter_map(|oid| entities.get(oid))
            .any(is_internal_org);
    }
    ent.name
        .chars()
        .any(|c| (0x4E00..=0x9FFF).contains(&(c as u32)))
}

fn format_date(mtime: i64) -> String {
    if mtime <= 0 {
        return String::new();
    }
    let z = mtime.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

const PROJECT_ONTOLOGY_HTML_TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<meta name="color-scheme" content="light dark" />
<title>项目本体拓扑</title>
<style>
  :root {
    --bg:#f5f6f8; --surface:#fff; --surface-2:#eef1f5; --border:rgba(15,23,42,.11); --border-s:rgba(15,23,42,.22);
    --text:#131822; --muted:#525d70; --subtle:#7a8599;
    --c-org:#2563eb; --c-ws:#0d9488; --c-client:#b45309; --c-internal:#475569; --c-deliv:#6d28d9; --c-risk:#dc2626; --c-ok:#0f766e;
  }
  @media (prefers-color-scheme:dark){ :root {
    --bg:#0e1013; --surface:#15181e; --surface-2:#1b2028; --border:rgba(255,255,255,.09); --border-s:rgba(255,255,255,.2);
    --text:#e8ecf2; --muted:#939eb0; --subtle:#667085;
    --c-org:#689bf2; --c-ws:#3ec4a5; --c-client:#e6ac4e; --c-internal:#9ba8bd; --c-deliv:#a693d9; --c-risk:#e56b6f; --c-ok:#3ec4a5;
  }}
  *{box-sizing:border-box;margin:0;padding:0}
  body{background:var(--bg);color:var(--text);font-family:-apple-system,BlinkMacSystemFont,"PingFang SC",sans-serif;font-size:13px;line-height:1.48}
  .wrap{padding:14px 16px 36px;max-width:1520px;margin:0 auto}
  .hd{display:flex;justify-content:space-between;align-items:flex-end;gap:12px;flex-wrap:wrap;padding-bottom:10px;border-bottom:1px solid var(--border)}
  .eyebrow{font-size:10.5px;font-weight:700;letter-spacing:.07em;color:var(--c-ws);text-transform:uppercase}
  h1{font-size:18px;font-weight:700;margin-top:2px}
  .sub{font-size:12px;color:var(--muted);margin-top:2px}
  .pills{display:flex;gap:6px;flex-wrap:wrap}
  .pill{font-size:11.5px;color:var(--muted);background:var(--surface);border:1px solid var(--border);border-radius:6px;padding:3px 9px}
  .pill strong{color:var(--text)}
  .shell{margin-top:12px;background:var(--surface);border:1px solid var(--border);border-radius:11px;overflow:hidden}
  .bar{display:flex;justify-content:space-between;align-items:center;gap:10px;padding:0 14px;background:var(--surface-2);border-bottom:1px solid var(--border);flex-wrap:wrap}
  .tabs{display:flex;gap:4px}
  .tabs button{position:relative;border:0;background:none;color:var(--muted);font:inherit;font-size:12.5px;font-weight:600;padding:10px 12px;cursor:pointer}
  .tabs button.active{color:var(--text)}
  .tabs button.active::after{content:"";position:absolute;left:8px;right:8px;bottom:0;border-bottom:2.5px solid var(--c-ws)}
  .cap{padding:7px 14px;border-bottom:1px solid var(--border);font-size:12px;color:var(--muted);display:flex;justify-content:space-between;align-items:center;gap:10px}
  .btn{border:1px solid var(--border);background:var(--surface);color:var(--text);border-radius:6px;padding:3px 9px;font-size:11.5px;cursor:pointer}
  .ws{display:grid;grid-template-columns:1fr 310px;min-height:660px}
  @media (max-width:980px){.ws{grid-template-columns:1fr}}
  .board{position:relative;padding:12px;background:var(--bg);overflow:auto}
  svg#lines{position:absolute;inset:0;width:100%;height:100%;pointer-events:none;z-index:4;overflow:visible}
  .grid3{position:relative;z-index:2;display:grid;grid-template-columns:220px minmax(380px,1fr) 230px;gap:10px;align-items:start}
  @media (max-width:860px){.grid3{grid-template-columns:1fr}}
  .lane,.lane-b{background:var(--surface);border:1px solid var(--border);border-radius:9px;padding:10px;display:flex;flex-direction:column;gap:8px}
  .lane-b{position:relative;z-index:2;margin-top:10px}
  .lhd{font-size:10.5px;font-weight:700;letter-spacing:.04em;color:var(--muted);text-transform:uppercase;display:flex;justify-content:space-between}
  .shd{font-size:10.5px;font-weight:650;color:var(--subtle);margin-top:3px}
  .ecard{background:var(--surface);border:1px solid var(--border);border-left:3.5px solid var(--c-internal);border-radius:7px;padding:7px 9px;cursor:pointer;transition:opacity .15s,box-shadow .15s}
  .ecard:hover{border-color:var(--border-s)}
  .ecard.sel{box-shadow:0 0 0 2px var(--c-ws)}
  .ecard.lit{box-shadow:0 0 0 1.5px var(--c-org)}
  .ecard.dim{opacity:.2}
  .k-org{border-left-color:var(--c-org)} .k-ws{border-left-color:var(--c-ws)} .k-client{border-left-color:var(--c-client)}
  .k-internal{border-left-color:var(--c-internal)} .k-deliv{border-left-color:var(--c-deliv)}
  .k-risk{border-left-color:var(--c-risk);background:linear-gradient(135deg,rgba(220,38,38,.045),transparent 65%),var(--surface)}
  .etag{font-size:9.5px;font-weight:700;text-transform:uppercase;margin-bottom:2px}
  .k-org .etag{color:var(--c-org)} .k-ws .etag{color:var(--c-ws)} .k-client .etag{color:var(--c-client)}
  .k-internal .etag{color:var(--c-internal)} .k-deliv .etag{color:var(--c-deliv)} .k-risk .etag{color:var(--c-risk)}
  .et{font-size:12px;font-weight:680;line-height:1.3}
  .es{font-size:11px;color:var(--muted);margin-top:2px;display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;overflow:hidden}
  .eps{display:flex;flex-wrap:wrap;gap:4px;margin-top:4px}
  .mp{font-size:10px;padding:1px 5px;border-radius:4px;font-weight:600}
  .mp-r{background:rgba(220,38,38,.12);color:var(--c-risk)} .mp-g{background:rgba(13,148,136,.13);color:var(--c-ok)} .mp-m{background:var(--surface-2);color:var(--muted)}
  .pgrid{display:grid;grid-template-columns:1fr 1fr;gap:6px}
  .wsrow{display:grid;grid-template-columns:repeat(auto-fit,minmax(120px,1fr));gap:7px}
  .rgrid{display:grid;grid-template-columns:1fr 1fr;gap:7px}
  .drow{display:grid;grid-template-columns:repeat(auto-fit,minmax(155px,1fr));gap:7px}
  .insp{border-left:1px solid var(--border);background:var(--surface);display:flex;flex-direction:column;max-height:860px}
  .ihd{padding:10px 12px;border-bottom:1px solid var(--border);font-weight:700;font-size:12px;display:flex;justify-content:space-between}
  .ibody{padding:11px 12px;overflow-y:auto;flex:1}
  .erow{border:1px solid var(--border);border-radius:7px;padding:7px 8px;margin-bottom:6px;background:var(--bg);cursor:pointer}
  .eq{margin-top:3px;font-size:11px;color:var(--muted);border-left:2px solid var(--border-s);padding-left:6px}
  .pbox{border:1px solid rgba(109,40,217,.28);background:rgba(109,40,217,.06);border-radius:8px;padding:8px 10px;margin:8px 0 10px;font-size:11.5px}
  .arts{padding:14px;display:none}
  .arts.active{display:block}
  .abar{display:flex;gap:8px;margin-bottom:10px;flex-wrap:wrap;align-items:center}
  .ainp{border:1px solid var(--border);background:var(--surface);color:var(--text);border-radius:7px;padding:6px 10px;font-size:12.5px;width:280px}
  .afilt{border:1px solid var(--border);background:var(--bg);color:var(--muted);border-radius:6px;padding:4px 9px;font-size:11.5px;cursor:pointer}
  .afilt.active{background:var(--text);color:var(--surface);border-color:var(--text)}
  table{width:100%;border-collapse:collapse;font-size:12px;border:1px solid var(--border)}
  th{text-align:left;padding:8px 10px;background:var(--surface-2);border-bottom:1px solid var(--border)}
  td{padding:7px 10px;border-bottom:1px solid var(--border);vertical-align:top}
  a.ulink{color:var(--c-org);text-decoration:none;word-break:break-all;font-size:11px}
</style>
</head>
<body>
<div class="wrap">
  <div class="hd">
    <div>
      <div class="eyebrow">UNTREAD PROJECT ONTOLOGY · LIVE KB V4</div>
      <h1 id="ptitle"></h1>
      <div class="sub" id="psub"></div>
    </div>
    <div class="pills" id="ppills"></div>
  </div>
  <div class="shell">
    <div class="bar">
      <div class="tabs" id="tabs">
        <button class="active" data-t="all">全景四泳道本体</button>
        <button data-t="risk">风险与阻塞链</button>
        <button data-t="artifacts">项目原始资料 <span id="art-badge"></span></button>
      </div>
      <button class="btn" id="clr" style="display:none">清除选中高亮</button>
    </div>
    <div class="cap" id="cap">静息态隐藏连线保持版面清爽；点击任意卡片高亮关联节点、绘制精准因果线并在右侧查看原文引文。</div>
    <div class="ws" id="topo">
      <div class="board" id="board">
        <svg id="lines"></svg>
        <div class="grid3" id="g3"></div>
        <div class="lane-b" id="lb"></div>
      </div>
      <aside class="insp">
        <div class="ihd"><span>节点证据与画像</span><span id="icnt" style="font-weight:400;color:var(--muted)"></span></div>
        <div class="ibody" id="ibody"></div>
      </aside>
    </div>
    <div class="arts" id="arts">
      <div class="abar">
        <input class="ainp" id="aq" placeholder="搜索项目原始邮件、飞书文档、群聊、PPT/PDF..." />
        <button class="afilt active" data-k="all">全部</button>
        <button class="afilt" data-k="mail">邮件</button>
        <button class="afilt" data-k="feishu">飞书文档/群</button>
        <button class="afilt" data-k="event">项目事件</button>
        <button class="afilt" data-k="doc">方案/文档</button>
        <span id="acnt" style="font-size:11.5px;color:var(--muted)"></span>
      </div>
      <div id="atbl"></div>
    </div>
  </div>
</div>
<script>
const D = __PAYLOAD__;
const esc = s => String(s||'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
document.getElementById('ptitle').textContent = D.project.name;
document.getElementById('psub').textContent = D.project.summary || `收束 ${D.project.roots_count} 个 KB 主体`;
document.getElementById('art-badge').textContent = `(${D.counts.artifacts})`;
document.getElementById('ppills').innerHTML = [
  `实体 <strong>${D.counts.nodes}</strong>`, `语义边 <strong>${D.counts.edges}</strong>`,
  `风险 <strong>${D.counts.tensions}</strong>`, `交付 <strong>${D.counts.deliverables}</strong>`,
  `原始资料 <strong>${D.counts.artifacts}</strong>`
].map(h=>`<span class="pill">${h}</span>`).join('');

const adj = {};
D.edges.forEach((e,i)=>{(adj[e.src]=adj[e.src]||[]).push(i);(adj[e.dst]=adj[e.dst]||[]).push(i);});
let tab='all', sel=null, akind='all';

const card = (id, cls, tag, pills='') => {
  const n = D.entities[id]; if(!n) return '';
  const sub = n.summary || n.role || n.org || '';
  return `<div class="ecard ${cls}" data-id="${esc(id)}"><div class="etag">${esc(tag)}</div><div class="et">${esc(n.name)}</div>${sub?`<div class="es">${esc(sub)}</div>`:''}${pills?`<div class="eps">${pills}</div>`:''}</div>`;
};

function renderTopo() {
  const L = D.lanes;
  const left = `<div class="lane"><div class="lhd"><span>客户与外部生态</span><span>${D.counts.ext_orgs}组织·${D.counts.ext_people}人</span></div>
    ${L.ext_orgs.map(id=>card(id,'k-org','外部组织')).join('') || '<div style="font-size:11px;color:var(--subtle)">内部项目</div>'}
    ${L.ext_people.length?`<div class="shd">客户侧干系人</div><div class="pgrid">${L.ext_people.map(id=>card(id,'k-client',D.entities[id]?.org||'外部')).join('')}</div>`:''}
  </div>`;
  const mid = `<div class="lane"><div class="lhd"><span>主计划 · 工作流 · 风险张力</span><span>DECISION LAYER</span></div>
    ${card(D.project.root_id,'k-ws','PROGRAM · 顶层计划',`<span class="mp mp-g">流 ${D.counts.workstreams}</span><span class="mp mp-r">风险 ${D.counts.tensions}</span><span class="mp mp-m">交付 ${D.counts.deliverables}</span>`)}
    ${L.workstreams.length?`<div class="wsrow">${L.workstreams.map((id,i)=>card(id,'k-ws',`WS-${i+1}`)).join('')}</div>`:''}
    ${L.tensions.length?`<div class="shd">核心风险与张力（Top ${L.tensions.length}/${D.counts.tensions}）</div><div class="rgrid">${L.tensions.map(id=>{
      const n=D.entities[id]; let p='';
      (n.targets||[]).forEach(t=>p+=`<span class="mp mp-r">阻塞→ ${esc(t.slice(0,12))}</span>`);
      (n.mitigated||[]).forEach(m=>p+=`<span class="mp mp-g">缓解：${esc(m.slice(0,12))}</span>`);
      return card(id,'k-risk','RISK · 风险',p);
    }).join('')}</div>`:''}
  </div>`;
  const right = `<div class="lane"><div class="lhd"><span>我方组织与干系人</span><span>${D.counts.int_people}人</span></div>
    ${L.int_orgs.map(id=>card(id,'k-org','我方组织')).join('')}
    ${L.int_people.length?`<div class="shd">我方干系人</div><div class="pgrid">${L.int_people.map(id=>card(id,'k-internal',(D.entities[id]?.role||'成员').slice(0,12),D.entities[id]?.private_profile?'<span class="mp mp-m">含沟通画像</span>':'')).join('')}</div>`:''}
  </div>`;
  document.getElementById('g3').innerHTML = left + mid + right;
  document.getElementById('lb').innerHTML = `<div class="lhd"><span>核心交付物与合同锚点</span><span>Top ${L.deliverables.length}/${D.counts.deliverables}</span></div>
    <div class="drow">${L.deliverables.map(id=>{
      const n=D.entities[id];
      return card(id,'k-deliv','交付/合同',n.blocker_cnt?`<span class="mp mp-r">${n.blocker_cnt} 风险阻塞</span>`:'<span class="mp mp-g">正常</span>');
    }).join('')||'<div style="font-size:11px;color:var(--subtle)">暂无结构化交付物</div>'}</div>`;
  document.querySelectorAll('.ecard').forEach(el=>{
    el.onclick=()=>{ sel = sel===el.dataset.id ? null : el.dataset.id; document.getElementById('clr').style.display=sel?'inline-block':'none'; updateFocus(); renderInsp(sel||D.project.root_id); };
  });
  updateFocus(); renderInsp(sel||D.project.root_id);
}

function updateFocus() {
  const cards = Array.from(document.querySelectorAll('.ecard'));
  const vis = new Set(cards.map(c=>c.dataset.id));
  const activeEdges = D.edges.filter(e=>vis.has(e.src)&&vis.has(e.dst));
  let lit = null;
  if (sel) {
    lit = new Set([sel]);
    activeEdges.forEach(e=>{ if(e.src===sel) lit.add(e.dst); if(e.dst===sel) lit.add(e.src); });
  } else if (tab==='risk') {
    lit = new Set([D.project.root_id]);
    cards.forEach(c=>{ if(c.classList.contains('k-risk')||c.classList.contains('k-deliv')) lit.add(c.dataset.id); });
  }
  cards.forEach(c=>{
    c.classList.remove('sel','lit','dim');
    if (sel && c.dataset.id===sel) c.classList.add('sel');
    if (lit) { if(lit.has(c.dataset.id)){ if(sel&&c.dataset.id!==sel) c.classList.add('lit'); } else c.classList.add('dim'); }
  });
  requestAnimationFrame(()=>drawLines(activeEdges));
}

function drawLines(activeEdges) {
  const svg = document.getElementById('lines');
  if (!sel) { svg.innerHTML = ''; return; }
  const b = document.getElementById('board'), br = b.getBoundingClientRect();
  svg.setAttribute('width', b.scrollWidth); svg.setAttribute('height', b.scrollHeight);
  const rects = {};
  b.querySelectorAll('.ecard').forEach(el=>{
    const r=el.getBoundingClientRect();
    rects[el.dataset.id]={x:r.left-br.left+b.scrollLeft,y:r.top-br.top+b.scrollTop,w:r.width,h:r.height,cx:r.left-br.left+b.scrollLeft+r.width/2,cy:r.top-br.top+b.scrollTop+r.height/2};
  });
  const list = activeEdges.filter(e=>(e.src===sel||e.dst===sel)&&rects[e.src]&&rects[e.dst]).slice(0,18);
  let out = `<defs><marker id="mr" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto"><path d="M0 1 L10 5 L0 9 z" fill="var(--c-risk)"/></marker><marker id="mg" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto"><path d="M0 1 L10 5 L0 9 z" fill="var(--c-ok)"/></marker><marker id="mb" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto"><path d="M0 1 L10 5 L0 9 z" fill="var(--c-org)"/></marker></defs>`;
  list.forEach(e=>{
    const a=rects[e.src], c=rects[e.dst];
    const isR=e.rel==='blocks'||e.rel==='conflicts_with', isG=e.rel==='mitigates';
    const col=isR?'var(--c-risk)':isG?'var(--c-ok)':'var(--c-org)';
    const mk=isR?'url(#mr)':isG?'url(#mg)':'url(#mb)';
    let x1=a.cx,y1=a.cy,x2=c.cx,y2=c.cy;
    if(Math.abs(a.cx-c.cx)>Math.abs(a.cy-c.cy)){ x1=a.cx<c.cx?a.x+a.w:a.x; x2=a.cx<c.cx?c.x:c.x+c.w; }
    else { y1=a.cy<c.cy?a.y+a.h:a.y; y2=a.cy<c.cy?c.y:c.y+c.h; }
    const cx=(x1+x2)/2, cy=(y1+y2)/2;
    const d = Math.abs(x2-x1)>Math.abs(y2-y1) ? `M${x1} ${y1} C${cx} ${y1},${cx} ${y2},${x2} ${y2}` : `M${x1} ${y1} C${x1} ${cy},${x2} ${cy},${x2} ${y2}`;
    out += `<path d="${d}" fill="none" stroke="${col}" stroke-width="1.8" stroke-dasharray="${e.confidence==='inferred'?'5 3':''}" marker-end="${mk}" opacity="0.88"/>`;
  });
  svg.innerHTML = out;
}

function renderInsp(id) {
  const n = D.entities[id]; if(!n) return;
  const idxs = adj[id]||[];
  document.getElementById('icnt').textContent = `${idxs.length} 条关系`;
  let phtml = '';
  if (n.private_profile) {
    const p = n.private_profile;
    phtml = `<div class="pbox"><div style="font-weight:700;color:var(--c-deliv);margin-bottom:4px">私有沟通画像（仅本人可见）</div>
      ${p.birth_date?`<div>生日：${esc(p.birth_date)} ${esc(p.birth_time||'')} ${esc(p.place||'')}</div>`:''}
      ${p.bazi?`<div>八字：${esc(p.bazi.pillars.join(' · '))}（日主 ${esc(p.bazi.day_master)}${p.bazi.hour_known?'':' · 时柱未知'}）</div>`:''}
      ${p.bazi_note?`<div>命盘注：${esc(p.bazi_note)}</div>`:''}
      ${p.personality?`<div>性格：${esc(p.personality)}</div>`:''}
      ${p.comm_style?`<div>沟通偏好：${esc(p.comm_style)}</div>`:''}
      ${p.taboos?`<div style="color:var(--c-risk)">雷区：${esc(p.taboos)}</div>`:''}
    </div>`;
  }
  document.getElementById('ibody').innerHTML = `<span class="mp mp-m">${esc(n.kind.toUpperCase())}</span>
    <div style="font-size:14.5px;font-weight:700;margin:4px 0 2px">${esc(n.name)}</div>
    <div style="font-size:11px;color:var(--subtle);word-break:break-all">${esc(n.id)}</div>
    ${n.summary?`<div style="font-size:12px;color:var(--muted);margin:6px 0 8px">${esc(n.summary)}</div>`:'<div style="height:6px"></div>'}
    ${phtml}
    ${idxs.slice(0,35).map(i=>{
      const e=D.edges[i], out=e.src===id, peer=D.entities[out?e.dst:e.src];
      return `<div class="erow" data-p="${esc(peer?.id||'')}"><div style="font-weight:700;font-size:11px;color:${e.rel==='blocks'?'var(--c-risk)':e.rel==='mitigates'?'var(--c-ok)':'var(--text)'}">${out?'→':'←'} ${esc(e.rel)}${e.role?' · '+esc(e.role):''}</div>
        <div style="font-weight:600;margin-top:2px">${esc(peer?.name||'')} <span class="mp mp-m">${esc(e.confidence)}</span></div>
        ${e.quote?`<div class="eq">“${esc(e.quote)}”</div>`:''}
        ${e.ev_title?`<div style="font-size:10.5px;color:var(--subtle);margin-top:2px">出处：${esc(e.ev_title)} (${esc(e.ev_kind)})</div>`:''}
      </div>`;
    }).join('')}`;
  document.querySelectorAll('#ibody .erow').forEach(el=>{ el.onclick=()=>{ if(el.dataset.p) renderInsp(el.dataset.p); }; });
}

function renderArts() {
  const q = document.getElementById('aq').value.trim().toLowerCase();
  const list = D.artifacts.filter(a=>{
    if (akind==='mail' && a.kind!=='feishu_mail') return false;
    if (akind==='feishu' && !['feishu_doc','feishu_wiki','feishu_chat'].includes(a.kind)) return false;
    if (akind==='event' && a.kind!=='project_event') return false;
    if (akind==='doc' && !['markdown','pptx','pdf','docx','xlsx','html','txt'].includes(a.kind)) return false;
    return !q || (a.title+' '+a.summary+' '+a.uri+' '+a.kind).toLowerCase().includes(q);
  });
  document.getElementById('acnt').textContent = `共 ${list.length} 份项目原始资料`;
  document.getElementById('atbl').innerHTML = `<table><thead><tr><th style="width:11%">类型</th><th style="width:11%">日期</th><th style="width:32%">标题</th><th style="width:46%">摘要与定位</th></tr></thead><tbody>` +
    list.map(a=>`<tr><td><span class="mp mp-m">${esc(a.kind)}</span></td><td>${esc(a.date||'—')}</td><td><strong>${esc(a.title)}</strong></td><td><div style="color:var(--muted);font-size:11.5px">${esc(a.summary||'—')}</div><div style="margin-top:2px">${a.uri.startsWith('http')?`<a class="ulink" href="${esc(a.uri)}" target="_blank">${esc(a.uri)}</a>`:`<span style="font-size:10.5px;color:var(--subtle);word-break:break-all">${esc(a.uri)}</span>`}</div></td></tr>`).join('') + `</tbody></table>`;
}

document.querySelectorAll('#tabs button').forEach(b=>b.onclick=()=>{
  document.querySelectorAll('#tabs button').forEach(x=>x.classList.remove('active')); b.classList.add('active');
  tab = b.dataset.t;
  const isA = tab==='artifacts';
  document.getElementById('topo').style.display = isA ? 'none' : 'grid';
  document.getElementById('arts').classList.toggle('active', isA);
  if (isA) renderArts(); else updateFocus();
});
document.querySelectorAll('.afilt').forEach(b=>b.onclick=()=>{
  document.querySelectorAll('.afilt').forEach(x=>x.classList.remove('active')); b.classList.add('active');
  akind = b.dataset.k; renderArts();
});
document.getElementById('aq').oninput = renderArts;
document.getElementById('clr').onclick = ()=>{ sel=null; document.getElementById('clr').style.display='none'; updateFocus(); renderInsp(D.project.root_id); };
window.addEventListener('resize', ()=>{ if(tab!=='artifacts') updateFocus(); });
renderTopo();
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use ut_kb::Store;

    #[test]
    fn renders_project_ontology_html_with_artifacts_and_owner_profile() {
        let dir = TempDir::new().unwrap();
        let kb_path = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&kb_path).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:proj:demo','project','work:project:demo','Demo Project','Demo summary','[]','2026-12-01'),
                       ('ent:deliverable:demo-d1','deliverable','work:project:demo','D1 Spec','Architecture doc','[]','2026-12-01'),
                       ('ent:tension:demo-r1','tension','work:project:demo','Audit Delay','Blocked by audit','[]','2026-12-01'),
                       ('ent:person:alex','person','work:project:demo','Alex Lin','Lead','[]','2026-12-01');
                     INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle,content_sha256) VALUES
                       ('art:mail:1','feishu_mail','online','work:project:demo','ent:proj:demo','m','https://example.com/mail/1','Demo Kickoff Mail','Weekly update',1765000000,'public_work','canonical','sha1');
                     INSERT INTO relations(src,dst,rel,weight,confidence,evidence_artifact,evidence_quote,meta_json,first_seen,last_seen) VALUES
                       ('ent:proj:demo','ent:deliverable:demo-d1','delivers',1.0,'inferred','art:mail:1','D1 Spec','{}','2026-12-01','2026-12-01'),
                       ('ent:tension:demo-r1','ent:deliverable:demo-d1','blocks',1.0,'inferred','art:mail:1','Blocked by audit','{}','2026-12-01','2026-12-01'),
                       ('ent:person:alex','ent:proj:demo','role_in',1.0,'inferred','art:mail:1','Lead','{\"role\":\"Tech Lead\"}','2026-12-01','2026-12-01');",
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let prof_path = super::super::person_profiles::people_profiles_path(dir.path());
        std::fs::create_dir_all(prof_path.parent().unwrap()).unwrap();
        std::fs::write(
            &prof_path,
            "version: 1\npeople:\n  ent:person:alex:\n    name: Alex Lin\n    birth_date: '1991-06-18'\n    comm_style: '直接讲结论'\n",
        )
        .unwrap();

        assert!(has_project_ontology(
            &kb_path,
            "proj_demo",
            "Demo Project",
            &[]
        ));
        let html = render_project_ontology_html(
            Some(dir.path()),
            &kb_path,
            "proj_demo",
            "Demo Project",
            Some("Demo summary"),
            &[],
        )
        .unwrap();
        assert!(html.contains("Demo Kickoff Mail"));
        assert!(html.contains("Audit Delay"));
        assert!(html.contains("直接讲结论"));
    }
}
