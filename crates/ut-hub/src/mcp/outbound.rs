//! Resolves an `untread.send` target against `ut-project.yaml` (※ review #11).
//!
//! Whether a bot send needs confirmation comes only from the project file. The agent's
//! `confirm_required` can tighten (ask anyway), never loosen. A target with no registered
//! `outbound_id` always needs confirmation, and sends as the owner always do (baseline 1).
//! For a registered outbound the target is the one the file names (resolved to an internal id via
//! `project_bindings`); an agent-supplied `target_ref` must match it.

use rusqlite::{Connection, OptionalExtension, params};
use ut_protocol::api::project::{
    BotChannelSpec, ChannelSpec, OutboundSpec, ProjectFile, SourceSpec,
};
use ut_protocol::api::types::{OutboundId, ProjectId};
use ut_protocol::api::views::{ChannelKind, Identity};
use ut_protocol::mcp::SendArgs;

/// The target and confirmation rule `untread.send` will enqueue with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedTarget {
    pub project_id: Option<ProjectId>,
    pub outbound_id: Option<OutboundId>,
    pub target_ref: String,
    pub target_display: String,
    pub confirm_required: bool,
}

/// Where a registered outbound points, before binding display names to internal ids.
enum Registered {
    /// `project_bindings(kind, display)` → `ref`.
    Bound { kind: &'static str, display: String },
    /// Email recipients as written in the file.
    Email(Vec<String>),
    /// Comment on an item of this repo / project; the agent names the item (`<repo>#<n>`).
    Repo(String),
}

pub(crate) fn resolve_target(
    conn: &Connection,
    args: &SendArgs,
    identity: Identity,
) -> Result<ResolvedTarget, String> {
    let tighten = args.confirm_required == Some(true);
    let display_arg = args
        .target_display
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let target_arg = args
        .target_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let Some(outbound_id) = args.outbound_id.clone() else {
        // Not registered: always ask.
        let target_ref = target_arg.ok_or("target_ref is required when no outbound_id is given")?;
        return Ok(ResolvedTarget {
            project_id: args.project_id.clone(),
            outbound_id: None,
            target_display: display_arg.unwrap_or_else(|| target_ref.clone()),
            target_ref,
            confirm_required: true,
        });
    };

    let (project_id, file) = find_outbound_project(conn, &outbound_id, args.project_id.as_ref())?;
    let spec = file
        .outbound
        .iter()
        .find(|o| outbound_spec_id(o) == &outbound_id)
        .ok_or("outbound_id not registered in ut-project.yaml")?;

    let (spec_identity, file_confirm, kind, registered) = match spec {
        OutboundSpec::Owner { channel, .. } => {
            let (kind, reg) = owner_channel(channel, &file)?;
            (Identity::Owner, true, kind, reg)
        }
        OutboundSpec::Bot {
            channel, confirm, ..
        } => {
            let (kind, reg) = bot_channel(channel, &file)?;
            (Identity::Bot, *confirm, kind, reg)
        }
    };
    if spec_identity != identity {
        return Err(format!(
            "outbound `{outbound_id}` is registered for identity `{}`",
            identity_str(spec_identity)
        ));
    }
    if kind != args.channel {
        return Err(format!(
            "outbound `{outbound_id}` is registered for a different channel"
        ));
    }

    let (target_ref, registered_display) = match registered {
        Registered::Bound { kind, display } => {
            let bound: Option<String> = conn
                .query_row(
                    "SELECT ref FROM project_bindings WHERE project_id = ?1 AND kind = ?2 AND display = ?3",
                    params![project_id.0, kind, display],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| format!("store: {e}"))?;
            let bound = bound.ok_or_else(|| {
                format!(
                    "`{display}` is not bound to an internal id yet; resolve it in the client first"
                )
            })?;
            if target_arg.as_ref().is_some_and(|t| *t != bound) {
                return Err(format!(
                    "target_ref does not match the target registered for outbound `{outbound_id}`"
                ));
            }
            (bound, display)
        }
        Registered::Email(to) => {
            let joined = to.join(", ");
            if target_arg.as_ref().is_some_and(|t| *t != joined) {
                return Err(format!(
                    "target_ref does not match the recipients registered for outbound `{outbound_id}`"
                ));
            }
            (joined.clone(), joined)
        }
        Registered::Repo(repo) => {
            let t = target_arg.ok_or("target_ref (<repo>#<number>) is required for comments")?;
            if t != repo && !t.starts_with(&format!("{repo}#")) {
                return Err(format!(
                    "target_ref must be an item of `{repo}` registered for outbound `{outbound_id}`"
                ));
            }
            (t.clone(), t)
        }
    };

    Ok(ResolvedTarget {
        project_id: Some(project_id),
        outbound_id: Some(outbound_id),
        target_display: display_arg.unwrap_or(registered_display),
        target_ref,
        confirm_required: identity == Identity::Owner || file_confirm || tighten,
    })
}

fn find_outbound_project(
    conn: &Connection,
    outbound_id: &OutboundId,
    project_id: Option<&ProjectId>,
) -> Result<(ProjectId, ProjectFile), String> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, config_json FROM projects
             WHERE archived_at IS NULL AND config_json IS NOT NULL",
        )
        .map_err(|e| format!("store: {e}"))?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| format!("store: {e}"))?;
    let mut found: Vec<(ProjectId, ProjectFile)> = Vec::new();
    for row in rows {
        let (id, json) = row.map_err(|e| format!("store: {e}"))?;
        if project_id.is_some_and(|p| p.0 != id) {
            continue;
        }
        let Ok(file) = serde_json::from_str::<ProjectFile>(&json) else {
            continue;
        };
        if file
            .outbound
            .iter()
            .any(|o| outbound_spec_id(o) == outbound_id)
        {
            found.push((ProjectId(id), file));
        }
    }
    match found.len() {
        0 => Err(format!(
            "outbound `{outbound_id}` is not registered in any ut-project.yaml"
        )),
        1 => Ok(found.remove(0)),
        _ => Err(format!(
            "outbound `{outbound_id}` exists in several projects; pass project_id"
        )),
    }
}

fn outbound_spec_id(o: &OutboundSpec) -> &OutboundId {
    match o {
        OutboundSpec::Owner { id, .. } | OutboundSpec::Bot { id, .. } => id,
    }
}

fn owner_channel(c: &ChannelSpec, file: &ProjectFile) -> Result<(ChannelKind, Registered), String> {
    Ok(match c {
        ChannelSpec::FeishuChat { chat } => (
            ChannelKind::FeishuChat,
            Registered::Bound {
                kind: "chat",
                display: chat.clone(),
            },
        ),
        ChannelSpec::FeishuDm { person } => (
            ChannelKind::FeishuDm,
            Registered::Bound {
                kind: "person",
                display: person.clone(),
            },
        ),
        ChannelSpec::Email { to, .. } => (ChannelKind::Email, Registered::Email(to.clone())),
        ChannelSpec::GithubComment { source } => (
            ChannelKind::GithubComment,
            Registered::Repo(source_repo(file, source.0.as_str())?),
        ),
        ChannelSpec::GitlabComment { source } => (
            ChannelKind::GitlabComment,
            Registered::Repo(source_repo(file, source.0.as_str())?),
        ),
    })
}

fn bot_channel(
    c: &BotChannelSpec,
    file: &ProjectFile,
) -> Result<(ChannelKind, Registered), String> {
    Ok(match c {
        BotChannelSpec::FeishuChat { chat } => (
            ChannelKind::FeishuChat,
            Registered::Bound {
                kind: "chat",
                display: chat.clone(),
            },
        ),
        BotChannelSpec::FeishuDm { person } => (
            ChannelKind::FeishuDm,
            Registered::Bound {
                kind: "person",
                display: person.clone(),
            },
        ),
        BotChannelSpec::GithubComment { source } => (
            ChannelKind::GithubComment,
            Registered::Repo(source_repo(file, source.0.as_str())?),
        ),
        BotChannelSpec::GitlabComment { source } => (
            ChannelKind::GitlabComment,
            Registered::Repo(source_repo(file, source.0.as_str())?),
        ),
    })
}

fn source_repo(file: &ProjectFile, source: &str) -> Result<String, String> {
    file.sources
        .iter()
        .find_map(|s| match s {
            SourceSpec::Github { id, repo, .. } if id.0 == source => Some(repo.clone()),
            SourceSpec::Gitlab { id, project, .. } if id.0 == source => Some(project.clone()),
            _ => None,
        })
        .ok_or_else(|| format!("source `{source}` not found in ut-project.yaml"))
}

fn identity_str(i: Identity) -> &'static str {
    match i {
        Identity::Owner => "owner",
        Identity::Bot => "bot",
    }
}
