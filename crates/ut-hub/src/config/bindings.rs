//! `project_bindings` for Feishu chats, from `ut-project.yaml`.
//!
//! A project file names its chats by display name (`sources: - kind: feishu_chat, chat: <name>`); the
//! binding pairs that name with the chat id the hub has met (`names`). Bindings are what the design
//! already reads them as: the project's own chats (outbox name lookup, the work-chat scope of MCP
//! reads, and now `events.project_id`). Only ids already in `names` are bound, so nothing becomes
//! addressable that wasn't before.

use rusqlite::{OptionalExtension, params};
use ut_protocol::api::project::{ProjectFile, SourceSpec};

use crate::store::WriteTx;

/// Display names of the Feishu chats a parsed project file lists (sources + outbound + group_agents).
fn feishu_chats(config_json: &str) -> Vec<String> {
    let Ok(f) = serde_json::from_str::<ProjectFile>(config_json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        let chat = raw.trim();
        if !chat.is_empty() && !out.iter().any(|x| x == chat) {
            out.push(chat.to_owned());
        }
    };
    for s in &f.sources {
        if let SourceSpec::FeishuChat { chat, .. } = s {
            push(chat);
        }
    }
    for ga in &f.group_agents {
        push(&ga.chat);
    }
    out
}

fn bind(tx: &WriteTx<'_>, project: &str, display: &str, chat_ref: &str) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
         VALUES (?1, 'chat', ?2, ?3, ?4)
         ON CONFLICT(project_id, kind, display) DO UPDATE SET ref = excluded.ref,
             resolved_at = excluded.resolved_at
         WHERE project_bindings.ref IS NOT excluded.ref",
    )?
    .execute(params![project, display, chat_ref, tx.now()])?;
    Ok(())
}

/// Binds each Feishu chat `project`'s file lists to the one chat id `names` has under that display
/// name (none or several: left unbound). Run when the project file changes. Returns how many chats
/// are bound now.
pub fn sync_project(tx: &WriteTx<'_>, project: &str) -> rusqlite::Result<usize> {
    let config: Option<String> = tx
        .prepare_cached("SELECT config_json FROM projects WHERE id = ?1 AND archived_at IS NULL")?
        .query_row([project], |r| r.get(0))
        .optional()?
        .flatten();
    let Some(config) = config else {
        return Ok(0);
    };
    let mut bound = 0;
    for display in feishu_chats(&config) {
        let refs: Vec<String> = tx
            .prepare_cached("SELECT ref FROM names WHERE kind = 'chat' AND trim(display) = ?1")?
            .query_map([&display], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        if let [chat_ref] = refs.as_slice() {
            bind(tx, project, &display, chat_ref)?;
            bound += 1;
        }
    }
    Ok(bound)
}

/// The project a Feishu chat belongs to: its binding, or (first sight of a chat whose name a project
/// file lists) the one project listing it, bound on the way. `None` when no project or several claim it.
pub fn project_for_chat(tx: &WriteTx<'_>, chat_ref: &str) -> rusqlite::Result<Option<String>> {
    let bound: Vec<String> = tx
        .prepare_cached(
            "SELECT DISTINCT b.project_id FROM project_bindings b
             JOIN projects p ON p.id = b.project_id AND p.archived_at IS NULL
             WHERE b.kind = 'chat' AND b.ref = ?1",
        )?
        .query_map([chat_ref], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    match bound.as_slice() {
        [one] => return Ok(Some(one.clone())),
        [] => {}
        _ => return Ok(None),
    }
    let display: Option<String> = tx
        .prepare_cached("SELECT trim(display) FROM names WHERE kind = 'chat' AND ref = ?1")?
        .query_row([chat_ref], |r| r.get(0))
        .optional()?;
    let Some(display) = display.filter(|d| !d.is_empty()) else {
        return Ok(None);
    };
    let projects: Vec<(String, String)> = tx
        .prepare_cached(
            "SELECT id, config_json FROM projects
             WHERE archived_at IS NULL AND config_json IS NOT NULL",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let claims: Vec<&String> = projects
        .iter()
        .filter(|(_, cfg)| feishu_chats(cfg).contains(&display))
        .map(|(id, _)| id)
        .collect();
    let [project] = claims.as_slice() else {
        return Ok(None);
    };
    bind(tx, project, &display, chat_ref)?;
    Ok(Some((*project).clone()))
}
