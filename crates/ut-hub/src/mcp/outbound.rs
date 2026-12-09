//! Resolves an `untread.send` target against `ut-project.yaml` (※ review #11, round 2 N2–N5).
//!
//! Whether a bot send needs confirmation comes only from the project file, and only once the owner
//! has confirmed it:
//! - The agent's `confirm_required` can tighten (ask anyway), never loosen.
//! - A target with no registered `outbound_id` always needs confirmation, and sends as the owner
//!   always do (baseline 1).
//! - ※ N2: a relaxation in the file (a bot outbound with `confirm: false`, whether newly added or
//!   flipped from `true`) takes effect only after the owner confirmed that exact entry. The
//!   confirmation lives in `kv` on the hub, which no agent tool writes; until then the send asks,
//!   and a 「看一眼」 card tells the owner the file asks for it. Agents may write `ut-project.yaml`,
//!   so the file alone must not widen what they can send unasked ("不自行放宽权限").
//! - ※ N5: a run without `SelfScope::Full` sends unasked only through its own lane's project.
//!
//! For a registered outbound the target is the one the file names (resolved to an internal id via
//! `project_bindings`); an agent-supplied `target` must name it. For an unregistered target the
//! agent's name goes to the outbox to resolve (round 2 division of work); it is never stored as a
//! `target_ref` here.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use ut_protocol::api::project::{
    BotChannelSpec, ChannelSpec, OutboundSpec, ProjectFile, SourceSpec,
};
use ut_protocol::api::types::{LaneId, OutboundId, ProjectId};
use ut_protocol::api::views::{ApprovalOption, ApprovalOptionKind, ChannelKind, Identity};
use ut_protocol::mcp::SendArgs;

use super::outbox::OutboxTarget;
use super::token::sha256_hex;
use crate::store::ids::new_id;
use crate::store::{StoreError, WriteTx};

/// The target and confirmation rule `untread.send` will enqueue with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedTarget {
    pub project_id: Option<ProjectId>,
    pub outbound_id: Option<OutboundId>,
    pub target: OutboxTarget,
    pub confirm_required: bool,
    /// A `confirm: false` in the file the owner has not confirmed yet (※ N2).
    pub unconfirmed: Option<Relaxation>,
}

/// Who is sending, as far as the confirmation rule cares.
#[derive(Debug, Clone)]
pub(crate) struct SendContext {
    /// Project of the run's lane (`lanes.project_id`).
    pub lane_project: Option<ProjectId>,
    /// `SelfScope::Full`: the owner in the client or DM may use any project's outbound.
    pub full: bool,
}

/// A bot outbound the file marks `confirm: false` and the owner has not confirmed (※ N2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Relaxation {
    pub project_id: ProjectId,
    pub outbound_id: OutboundId,
    /// `sha256` of the entry's canonical JSON: any edit to it needs a new confirmation.
    pub spec_hash: String,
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
    ctx: &SendContext,
) -> Result<ResolvedTarget, String> {
    let tighten = args.confirm_required == Some(true);
    let target_arg = args
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let Some(outbound_id) = args.outbound_id.clone() else {
        // Not registered: always ask; the outbox resolves the name.
        let name = target_arg.ok_or("target is required when no outbound_id is given")?;
        return Ok(ResolvedTarget {
            project_id: args.project_id.clone().or_else(|| ctx.lane_project.clone()),
            outbound_id: None,
            target: OutboxTarget::Name(name),
            confirm_required: true,
            unconfirmed: None,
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

    let target_ref = match registered {
        Registered::Bound { kind, display } => {
            if target_arg.as_ref().is_some_and(|t| *t != display) {
                return Err(format!(
                    "target does not match the target registered for outbound `{outbound_id}`"
                ));
            }
            let bound: Option<String> = conn
                .query_row(
                    "SELECT ref FROM project_bindings WHERE project_id = ?1 AND kind = ?2 AND display = ?3",
                    params![project_id.0, kind, display],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| format!("store: {e}"))?;
            bound.ok_or_else(|| {
                format!(
                    "`{display}` is not bound to an internal id yet; resolve it in the client first"
                )
            })?
        }
        Registered::Email(to) => {
            let joined = to.join(", ");
            if target_arg.as_ref().is_some_and(|t| *t != joined) {
                return Err(format!(
                    "target does not match the recipients registered for outbound `{outbound_id}`"
                ));
            }
            joined
        }
        Registered::Repo(repo) => {
            let t = target_arg.ok_or("target (<repo>#<number>) is required for comments")?;
            if t != repo && !t.starts_with(&format!("{repo}#")) {
                return Err(format!(
                    "target must be an item of `{repo}` registered for outbound `{outbound_id}`"
                ));
            }
            t
        }
    };

    // ※ N2: `confirm: false` counts only once the owner confirmed this exact entry.
    let mut unconfirmed = None;
    let file_confirm = if file_confirm {
        true
    } else {
        let spec_hash = outbound_spec_hash(spec);
        if confirmed_spec_hash(conn, &project_id, &outbound_id)?.as_deref() == Some(&spec_hash) {
            false
        } else {
            unconfirmed = Some(Relaxation {
                project_id: project_id.clone(),
                outbound_id: outbound_id.clone(),
                spec_hash,
            });
            true
        }
    };
    // ※ N5: outside `Full`, another project's outbound always asks.
    let cross_project = !ctx.full && ctx.lane_project.as_ref() != Some(&project_id);

    Ok(ResolvedTarget {
        project_id: Some(project_id),
        outbound_id: Some(outbound_id),
        target: OutboxTarget::Ref(target_ref),
        confirm_required: identity == Identity::Owner || file_confirm || tighten || cross_project,
        unconfirmed,
    })
}

/// `kv` key holding the owner's confirmation of one bot outbound entry (※ N2). Only the approval
/// handler writes it, through [`confirm_outbound`]; no agent tool reaches `kv`.
fn confirm_key(project_id: &ProjectId, outbound_id: &OutboundId) -> String {
    format!("outbound_confirmed:{}:{}", project_id.0, outbound_id.0)
}

/// `kv` key marking that a 「看一眼」 card for this exact entry was raised (one card per edit).
fn glance_key(r: &Relaxation) -> String {
    format!(
        "outbound_glance:{}:{}:{}",
        r.project_id.0, r.outbound_id.0, r.spec_hash
    )
}

/// `sha256` of the outbound entry's canonical JSON.
pub(crate) fn outbound_spec_hash(spec: &OutboundSpec) -> String {
    sha256_hex(serde_json::to_string(spec).unwrap_or_default().as_bytes())
}

fn confirmed_spec_hash(
    conn: &Connection,
    project_id: &ProjectId,
    outbound_id: &OutboundId,
) -> Result<Option<String>, String> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value_json FROM kv WHERE key = ?1",
            params![confirm_key(project_id, outbound_id)],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("store: {e}"))?;
    Ok(raw
        .and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok())
        .and_then(|v| v["spec_hash"].as_str().map(str::to_owned)))
}

/// Records the owner's confirmation of a relaxation (called when the owner approves its 「看一眼」
/// card; the approval handler wires this). Never reachable from an agent tool.
pub fn confirm_outbound(
    tx: &WriteTx<'_>,
    project_id: &ProjectId,
    outbound_id: &OutboundId,
    spec_hash: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![
            confirm_key(project_id, outbound_id),
            json!({ "spec_hash": spec_hash, "confirmed_at": tx.now() }).to_string(),
            tx.now()
        ],
    )?;
    Ok(())
}

/// Raises one 「看一眼」 card per unconfirmed relaxation (deduplicated per entry version). Called
/// by `untread.send` when it meets one; the project-file sync calls it too once it lands.
pub(crate) fn raise_relaxation_glance(
    tx: &WriteTx<'_>,
    origin_lane: &LaneId,
    r: &Relaxation,
) -> Result<(), StoreError> {
    let marker = glance_key(r);
    let seen: Option<i64> = tx
        .query_row("SELECT 1 FROM kv WHERE key = ?1", params![marker], |row| {
            row.get(0)
        })
        .optional()?;
    if seen.is_some() {
        return Ok(());
    }
    let options = [
        ApprovalOption {
            id: "approve".into(),
            label: "允许免确认".into(),
            kind: ApprovalOptionKind::Approve,
        },
        ApprovalOption {
            id: "reject".into(),
            label: "仍要确认".into(),
            kind: ApprovalOptionKind::Reject,
        },
    ];
    let id = new_id("ap");
    tx.execute(
        "INSERT INTO approvals(id, kind, status, origin_lane, title, detail, options_json, created_at)
         VALUES (?1, 'glance', 'pending', ?2, ?3, ?4, ?5, ?6)",
        params![
            id,
            origin_lane.0,
            format!("ut-project.yaml 想让「{}」免确认外发", r.outbound_id.0),
            json!({
                "what": "outbound_relaxation",
                "project_id": r.project_id.0,
                "outbound_id": r.outbound_id.0,
                "spec_hash": r.spec_hash,
                "note": "确认前这个渠道的机器人外发仍逐条要确认。",
            })
            .to_string(),
            serde_json::to_string(&options).unwrap_or_else(|_| "[]".to_owned()),
            tx.now(),
        ],
    )?;
    tx.execute(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)",
        params![marker, json!({ "approval_id": id }).to_string(), tx.now()],
    )?;
    Ok(())
}

/// `reply_to` on a send that skips confirmation must be a message of the target (round 2 N4).
/// Stays on the hub side until the outbox checks it itself (#364).
pub(crate) fn check_reply_to(
    conn: &Connection,
    reply_to: &str,
    target_ref: &str,
) -> Result<(), String> {
    let ok: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM messages WHERE msg_ref = ?1 AND chat_ref = ?2 LIMIT 1",
            params![reply_to, target_ref],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("store: {e}"))?;
    ok.map(|_| ())
        .ok_or_else(|| "reply_to is not a message of the registered target".to_owned())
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
