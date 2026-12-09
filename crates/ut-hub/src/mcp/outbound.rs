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
//! - Round 3: the confirmation covers the entry *and* what it resolves to (bound ref, `sources[]`
//!   repo, recipients); [`confirm_outbound`] re-reads the file and accepts only the current hash;
//!   the card is written by the hub from the resolved entry, one pending card per entry.
//!
//! For a registered outbound the target is the one the file names (resolved to an internal id via
//! `project_bindings`); an agent-supplied `target` must name it. For an unregistered target the
//! agent's name goes to the outbox to resolve (round 2 division of work); it is never stored as a
//! `target_ref` here.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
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
    /// A bot entry the file currently marks `confirm: true`: remembered so a later flip to `false`
    /// reads as 「由要确认改为免确认」 on the card (round 3 #2).
    pub strict_entry: Option<(ProjectId, OutboundId)>,
}

/// Who is sending, as far as the confirmation rule cares.
#[derive(Debug, Clone)]
pub(crate) struct SendContext {
    /// Project of the run's lane (`lanes.project_id`).
    pub lane_project: Option<ProjectId>,
    /// `SelfScope::Full`: the owner in the client or DM may use any project's outbound.
    pub full: bool,
}

/// Where a registered outbound points once its display name is bound (round 3 #1, #2). Part of
/// the confirmation hash, and what the 「看一眼」 card shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Destination {
    /// `chat` | `person` | `email` | `repo`.
    pub kind: &'static str,
    pub display: String,
    #[serde(rename = "ref")]
    pub target_ref: String,
}

/// A bot outbound the file marks `confirm: false` and the owner has not confirmed (※ N2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Relaxation {
    pub project_id: ProjectId,
    pub outbound_id: OutboundId,
    pub channel: ChannelKind,
    pub dest: Destination,
    /// [`entry_hash`] of the entry and its resolved destination: editing either (including the
    /// `sources[]` repo or the binding behind a display name) needs a new confirmation.
    pub spec_hash: String,
}

/// One `outbound` entry as it resolves right now.
struct Entry {
    identity: Identity,
    file_confirm: bool,
    channel: ChannelKind,
    dest: Destination,
    hash: String,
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

/// Resolves `spec` (of `project_id`'s `file`) to its destination and confirmation hash.
fn load_entry(
    conn: &Connection,
    project_id: &ProjectId,
    file: &ProjectFile,
    spec: &OutboundSpec,
) -> Result<Entry, String> {
    let (identity, file_confirm, channel, registered) = match spec {
        OutboundSpec::Owner { channel, .. } => {
            let (kind, reg) = owner_channel(channel, file)?;
            (Identity::Owner, true, kind, reg)
        }
        OutboundSpec::Bot {
            channel, confirm, ..
        } => {
            let (kind, reg) = bot_channel(channel, file)?;
            (Identity::Bot, *confirm, kind, reg)
        }
    };
    let dest = match registered {
        Registered::Bound { kind, display } => {
            let bound: Option<String> = conn
                .query_row(
                    "SELECT ref FROM project_bindings WHERE project_id = ?1 AND kind = ?2 AND display = ?3",
                    params![project_id.0, kind, display],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| format!("store: {e}"))?;
            let target_ref = bound.ok_or_else(|| {
                format!(
                    "`{display}` is not bound to an internal id yet; resolve it in the client first"
                )
            })?;
            Destination {
                kind,
                display,
                target_ref,
            }
        }
        Registered::Email(to) => {
            let joined = to.join(", ");
            Destination {
                kind: "email",
                display: joined.clone(),
                target_ref: joined,
            }
        }
        Registered::Repo(repo) => Destination {
            kind: "repo",
            display: repo.clone(),
            target_ref: repo,
        },
    };
    let hash = entry_hash(spec, &dest);
    Ok(Entry {
        identity,
        file_confirm,
        channel,
        dest,
        hash,
    })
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
            strict_entry: None,
        });
    };

    let (project_id, file) = find_outbound_project(conn, &outbound_id, args.project_id.as_ref())?;
    let spec = file
        .outbound
        .iter()
        .find(|o| outbound_spec_id(o) == &outbound_id)
        .ok_or("outbound_id not registered in ut-project.yaml")?;
    let entry = load_entry(conn, &project_id, &file, spec)?;

    if entry.identity != identity {
        return Err(format!(
            "outbound `{outbound_id}` is registered for identity `{}`",
            identity_str(entry.identity)
        ));
    }
    if entry.channel != args.channel {
        return Err(format!(
            "outbound `{outbound_id}` is registered for a different channel"
        ));
    }

    let target_ref = if entry.dest.kind == "repo" {
        // Round 3 #5: a comment goes on one item, `<repo>#<number>`; the bare repo is no target.
        let repo = &entry.dest.target_ref;
        let t = target_arg.ok_or("target (<repo>#<number>) is required for comments")?;
        let item_ok = t
            .strip_prefix(repo.as_str())
            .and_then(|rest| rest.strip_prefix('#'))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if !item_ok {
            return Err(format!(
                "target must be `{repo}#<number>` for outbound `{outbound_id}`"
            ));
        }
        t
    } else {
        if target_arg
            .as_ref()
            .is_some_and(|t| *t != entry.dest.display)
        {
            return Err(format!(
                "target does not match the target registered for outbound `{outbound_id}`"
            ));
        }
        entry.dest.target_ref.clone()
    };

    // ※ N2: `confirm: false` counts only once the owner confirmed this exact entry and destination.
    let mut unconfirmed = None;
    let file_confirm = if entry.file_confirm {
        true
    } else if confirmed_spec_hash(conn, &project_id, &outbound_id)?.as_deref() == Some(&entry.hash)
    {
        false
    } else {
        unconfirmed = Some(Relaxation {
            project_id: project_id.clone(),
            outbound_id: outbound_id.clone(),
            channel: entry.channel,
            dest: entry.dest.clone(),
            spec_hash: entry.hash.clone(),
        });
        true
    };
    let strict_entry = (entry.identity == Identity::Bot && entry.file_confirm)
        .then(|| (project_id.clone(), outbound_id.clone()));
    // ※ N5: outside `Full`, another project's outbound always asks.
    let cross_project = !ctx.full && ctx.lane_project.as_ref() != Some(&project_id);

    Ok(ResolvedTarget {
        project_id: Some(project_id),
        outbound_id: Some(outbound_id),
        target: OutboxTarget::Ref(target_ref),
        confirm_required: identity == Identity::Owner || file_confirm || tighten || cross_project,
        unconfirmed,
        strict_entry,
    })
}

/// `kv` key holding the owner's confirmation of one bot outbound entry (※ N2). Only the approval
/// handler writes it, through [`confirm_outbound`]; no agent tool reaches `kv`.
fn confirm_key(project_id: &ProjectId, outbound_id: &OutboundId) -> String {
    format!("outbound_confirmed:{}:{}", project_id.0, outbound_id.0)
}

/// `kv` key set once the entry was seen as `confirm: true` since the owner's last confirmation.
fn was_strict_key(project_id: &ProjectId, outbound_id: &OutboundId) -> String {
    format!("outbound_was_strict:{}:{}", project_id.0, outbound_id.0)
}

/// `sha256` over the entry's canonical JSON and the destination it resolves to (round 3 #1): the
/// file's display name alone could keep its text while the binding or `sources[]` repo changes.
pub(crate) fn entry_hash(spec: &OutboundSpec, dest: &Destination) -> String {
    let canonical = json!({ "spec": spec, "resolved": dest });
    sha256_hex(canonical.to_string().as_bytes())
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

/// The relaxation `project_id`'s file asks for right now, if any (re-read, re-resolved).
pub(crate) fn current_relaxation(
    conn: &Connection,
    project_id: &ProjectId,
    outbound_id: &OutboundId,
) -> Result<Option<Relaxation>, String> {
    let json: Option<String> = conn
        .query_row(
            "SELECT config_json FROM projects
             WHERE id = ?1 AND archived_at IS NULL AND config_json IS NOT NULL",
            params![project_id.0],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("store: {e}"))?;
    let Some(json) = json else {
        return Ok(None);
    };
    let file: ProjectFile = serde_json::from_str(&json).map_err(|e| e.to_string())?;
    let Some(spec) = file
        .outbound
        .iter()
        .find(|o| outbound_spec_id(o) == outbound_id)
    else {
        return Ok(None);
    };
    let entry = load_entry(conn, project_id, &file, spec)?;
    if entry.identity != Identity::Bot || entry.file_confirm {
        return Ok(None);
    }
    Ok(Some(Relaxation {
        project_id: project_id.clone(),
        outbound_id: outbound_id.clone(),
        channel: entry.channel,
        dest: entry.dest,
        spec_hash: entry.hash,
    }))
}

/// What [`confirm_outbound`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmOutcome {
    /// Recorded: the entry with this hash now sends without asking.
    Confirmed,
    /// The file (or a binding / source it resolves through) changed since the card was raised, or
    /// no longer asks for a relaxation: nothing recorded. The approval handler marks the card
    /// `superseded`; a newer card is pending or raised on the next send.
    Stale,
}

/// Records the owner's confirmation of a relaxation, called by the approval handler when the owner
/// approves its 「看一眼」 card with the card's `detail.spec_hash`. Never reachable from an agent
/// tool. Round 3 #3: re-reads `ut-project.yaml` and re-resolves the destination in this same
/// transaction, and records only a hash equal to what the entry is now — approving an old card
/// after the agent edited the file confirms nothing.
pub fn confirm_outbound(
    tx: &WriteTx<'_>,
    project_id: &ProjectId,
    outbound_id: &OutboundId,
    spec_hash: &str,
) -> Result<ConfirmOutcome, StoreError> {
    // An entry that does not resolve (unbound name, missing source) has nothing to confirm.
    let current = current_relaxation(tx, project_id, outbound_id).unwrap_or(None);
    if current.as_ref().map(|r| r.spec_hash.as_str()) != Some(spec_hash) {
        return Ok(ConfirmOutcome::Stale);
    }
    tx.execute(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![
            confirm_key(project_id, outbound_id),
            json!({ "spec_hash": spec_hash, "confirmed_at": tx.now() }).to_string(),
            tx.now()
        ],
    )?;
    tx.execute(
        "DELETE FROM kv WHERE key = ?1",
        params![was_strict_key(project_id, outbound_id)],
    )?;
    Ok(ConfirmOutcome::Confirmed)
}

/// After [`resolve_target`], in the send's transaction: remembers a strict bot entry and raises the
/// 「看一眼」 card for an unconfirmed relaxation.
pub(crate) fn record_sighting(
    tx: &WriteTx<'_>,
    origin_lane: &LaneId,
    target: &ResolvedTarget,
) -> Result<(), StoreError> {
    if let Some((p, o)) = &target.strict_entry {
        tx.execute(
            "INSERT OR IGNORE INTO kv(key, value_json, updated_at) VALUES (?1, '{}', ?2)",
            params![was_strict_key(p, o), tx.now()],
        )?;
    }
    if let Some(r) = &target.unconfirmed {
        raise_relaxation_glance(tx, origin_lane, r)?;
    }
    Ok(())
}

fn channel_label(c: ChannelKind) -> &'static str {
    match c {
        ChannelKind::FeishuChat => "飞书群",
        ChannelKind::FeishuDm => "飞书私聊",
        ChannelKind::Email => "邮件",
        ChannelKind::GithubComment => "GitHub 评论",
        ChannelKind::GitlabComment => "GitLab 评论",
    }
}

/// Raises the 「看一眼」 card for an unconfirmed relaxation and returns its id. Round 3 #2, #3: the
/// hub writes title and detail from the resolved entry (channel, destination name and ref, what
/// changed) — the agent-chosen id is only secondary; a pending card for the same version is
/// reused, and pending cards for older versions of the entry are marked `superseded`. Called by
/// `untread.send` when it meets one; the project-file sync calls it too once it lands.
pub(crate) fn raise_relaxation_glance(
    tx: &WriteTx<'_>,
    origin_lane: &LaneId,
    r: &Relaxation,
) -> Result<String, StoreError> {
    let pending: Vec<(String, Option<String>)> = tx
        .prepare_cached(
            "SELECT id, json_extract(detail, '$.spec_hash') FROM approvals
             WHERE kind = 'glance' AND status = 'pending'
               AND json_valid(detail)
               AND json_extract(detail, '$.what') = 'outbound_relaxation'
               AND json_extract(detail, '$.project_id') = ?1
               AND json_extract(detail, '$.outbound_id') = ?2",
        )?
        .query_map(params![r.project_id.0, r.outbound_id.0], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<Result<_, _>>()?;
    if let Some((id, _)) = pending
        .iter()
        .find(|(_, h)| h.as_deref() == Some(r.spec_hash.as_str()))
    {
        return Ok(id.clone());
    }

    let was_strict: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM kv WHERE key = ?1",
            params![was_strict_key(&r.project_id, &r.outbound_id)],
            |row| row.get(0),
        )
        .optional()?;
    let confirmed_before = confirmed_spec_hash(tx, &r.project_id, &r.outbound_id)
        .ok()
        .flatten()
        .is_some();
    let (change, change_text) = if was_strict.is_some() {
        ("flipped", "由「逐条确认」改为免确认")
    } else if confirmed_before {
        ("changed", "已确认过的免确认条目被改动")
    } else {
        ("new", "新增的免确认渠道")
    };
    let label = channel_label(r.channel);
    let title = format!(
        "允许机器人免确认发到{label}「{}」？（{change_text}）",
        r.dest.display
    );
    let text = format!(
        "ut-project.yaml 要让机器人发到{label}「{}」（{}）时不再逐条确认。{change_text}。\
         确认前这个渠道的机器人外发仍逐条要确认。条目 id：{}",
        r.dest.display, r.dest.target_ref, r.outbound_id.0
    );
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
            title,
            json!({
                "what": "outbound_relaxation",
                "text": text,
                "channel": r.channel,
                "target_display": r.dest.display,
                "target_ref": r.dest.target_ref,
                "change": change,
                "project_id": r.project_id.0,
                "outbound_id": r.outbound_id.0,
                "spec_hash": r.spec_hash,
            })
            .to_string(),
            serde_json::to_string(&options).unwrap_or_else(|_| "[]".to_owned()),
            tx.now(),
        ],
    )?;
    for (old, _) in &pending {
        tx.execute(
            "UPDATE approvals SET status = 'superseded', superseded_by = ?1
             WHERE id = ?2 AND status = 'pending'",
            params![id, old],
        )?;
    }
    Ok(id)
}

/// `reply_to` must be a stored Feishu message of the target: in a chat, a message of that chat; in
/// a DM, a `p2p` message from the target person (round 3 new finding 8, same rule as #364's
/// `outbox::reply_context`: the transport replies by message id alone).
///
/// TODO(#364): once the outbox lands it checks this itself for every send; drop the hub-side call
/// in `untread.send` then (the stub keeps using this one).
pub(crate) fn check_reply_to(
    conn: &Connection,
    channel: ChannelKind,
    reply_to: &str,
    target_ref: &str,
) -> Result<(), String> {
    if !matches!(channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm) {
        return Err("reply_to is only supported for Feishu messages".to_owned());
    }
    let row: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT chat_ref, sender_ref, json_extract(media_json, '$.chat_type')
             FROM messages WHERE surface = 'feishu' AND msg_ref = ?1",
            params![reply_to],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| format!("store: {e}"))?;
    let Some((chat_ref, sender_ref, chat_type)) = row else {
        return Err("reply_to is not a stored message".to_owned());
    };
    let same_place = match channel {
        ChannelKind::FeishuChat => chat_ref == target_ref,
        _ => chat_type.as_deref() == Some("p2p") && sender_ref == target_ref,
    };
    if same_place {
        Ok(())
    } else {
        Err("reply_to is not a message of the target".to_owned())
    }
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
