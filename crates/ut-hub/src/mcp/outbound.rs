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
//!   repo + normalized GitLab host, recipients); [`confirm_outbound`] re-reads the file and accepts
//!   only the current hash; the card is written by the hub from the resolved entry, one pending
//!   card per entry.
//! - Round 4: tightening an entry (`confirm: true`, deleting it, or switching to `as: owner`) must
//!   clear its old `outbound_confirmed:<p>:<o>` so a later edit back to `confirm: false` cannot
//!   reuse the stale confirmation. [`record_sighting`] reconciles the project's confirmations in
//!   the send's transaction, and the project-file sync MUST call
//!   [`reconcile_outbound_confirmations`] in the same transaction whenever `projects.config_json`
//!   is written so every confirmation that no longer matches the current file is dropped
//!   immediately.
//!
//! For a registered outbound the target is the one the file names (resolved to an internal id via
//! `project_bindings`); an agent-supplied `target` must name it. For an unregistered target the
//! agent's name goes to the outbox to resolve (round 2 division of work); it is never stored as a
//! `target_ref` here.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::json;
use ut_protocol::api::policy::MAIN_LANE_ID;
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
    /// `true` when the hub-wide owner-managed Bot allowlist (`bot_outbound_allow:*`) may skip
    /// confirmation: only for `Identity::Bot`, not tightened by caller, and never `OriginKind::Other`.
    pub allow_bot_whitelist: bool,
    /// Owner's Feishu `open_id`, used when resolving `feishu_dm` `"owner"` aliases.
    pub owner_ref: Option<String>,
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
    /// Original display name written in `ut-project.yaml` for a bound Feishu target, kept so
    /// `untread.send(outbound_id, target)` still accepts the file's name after a live rename.
    bound_display: Option<String>,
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

/// Internal error distinguishing store failures (which must surface as [`StoreError`]) from
/// invalid / unresolved project config entries (which turn into user-facing refusal or `Stale`).
#[derive(Debug)]
pub(crate) enum ResolveError {
    Store(StoreError),
    Invalid(String),
}

impl From<StoreError> for ResolveError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<rusqlite::Error> for ResolveError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(StoreError::from(e))
    }
}

impl ResolveError {
    fn into_message(self) -> String {
        match self {
            Self::Store(e) => format!("store: {e}"),
            Self::Invalid(msg) => msg,
        }
    }
}

/// Resolves `spec` (of `project_id`'s `file`) to its destination and confirmation hash.
fn load_entry(
    conn: &Connection,
    project_id: &ProjectId,
    file: &ProjectFile,
    spec: &OutboundSpec,
) -> Result<Entry, ResolveError> {
    validate_safe_config_id("outbound id", &outbound_spec_id(spec).0)
        .map_err(ResolveError::Invalid)?;
    let (identity, file_confirm, channel, registered) = match spec {
        OutboundSpec::Owner { channel, .. } => {
            let (kind, reg) = owner_channel(channel, file).map_err(ResolveError::Invalid)?;
            (Identity::Owner, true, kind, reg)
        }
        OutboundSpec::Bot {
            channel, confirm, ..
        } => {
            let (kind, reg) = bot_channel(channel, file).map_err(ResolveError::Invalid)?;
            (Identity::Bot, *confirm, kind, reg)
        }
    };
    let (dest, bound_display) = match registered {
        Registered::Bound { kind, display } => {
            let bound: Option<String> = conn
                .query_row(
                    "SELECT ref FROM project_bindings WHERE project_id = ?1 AND kind = ?2 AND display = ?3",
                    params![project_id.0, kind, display],
                    |r| r.get(0),
                )
                .optional()?;
            let target_ref = bound.ok_or_else(|| {
                ResolveError::Invalid(format!(
                    "`{display}` is not bound to an internal id yet; resolve it in the client first"
                ))
            })?;
            // Resolve the live display name from `names` (showing `实时名（绑定名）` when renamed,
            // refusing ambiguous names) and include it in `entry_hash` so a group rename
            // automatically invalidates any prior confirmation.
            let resolved_display = crate::outbox::resolve_target_display(
                conn,
                Some(&project_id.0),
                channel,
                &target_ref,
            )
            .map_err(|e| match e {
                crate::outbox::OutboxError::Store(s) => ResolveError::Store(s),
                other => ResolveError::Invalid(other.to_string()),
            })?;
            (
                Destination {
                    kind,
                    display: resolved_display,
                    target_ref,
                },
                Some(display),
            )
        }
        Registered::Email(to) => {
            let joined = to.join(", ");
            (
                Destination {
                    kind: "email",
                    display: joined.clone(),
                    target_ref: joined,
                },
                None,
            )
        }
        Registered::Repo(repo) => (
            Destination {
                kind: "repo",
                display: repo.clone(),
                target_ref: repo,
            },
            None,
        ),
    };
    let hash = entry_hash(spec, &dest);
    Ok(Entry {
        identity,
        file_confirm,
        channel,
        dest,
        bound_display,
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
        // Not registered in `ut-project.yaml`: still check the owner-managed hub-wide Bot
        // allowlist (`bot_outbound_allow:*`) after safely resolving the target ref.
        // Baseline 1 (`Owner`), `@all`, missing Bot Git creds, and `OriginKind::Other` stay locked.
        let name = target_arg.ok_or("target is required when no outbound_id is given")?;
        if identity == Identity::Bot
            && !tighten
            && ctx.allow_bot_whitelist
            && let Ok(resolved_ref) = crate::outbox::port::resolve_target_ref_in_tx(
                conn,
                args.channel,
                &OutboxTarget::Name(name.clone()),
                ctx.owner_ref.as_deref(),
            )
            && crate::outbox::bot_allow::is_allowed(conn, args.channel, &resolved_ref)
                .map_err(|e| format!("store: {e}"))?
        {
            return Ok(ResolvedTarget {
                project_id: args.project_id.clone().or_else(|| ctx.lane_project.clone()),
                outbound_id: None,
                target: OutboxTarget::Ref(resolved_ref),
                confirm_required: false,
                unconfirmed: None,
                strict_entry: None,
            });
        }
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
    let entry = load_entry(conn, &project_id, &file, spec).map_err(ResolveError::into_message)?;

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
        if target_arg.as_ref().is_some_and(|t| {
            *t != entry.dest.display && entry.bound_display.as_deref() != Some(t.as_str())
        }) {
            return Err(format!(
                "target does not match the target registered for outbound `{outbound_id}`"
            ));
        }
        entry.dest.target_ref.clone()
    };

    // ※ N2: `confirm: false` counts only once the owner confirmed this exact entry and destination.
    // An active owner-managed hub-wide Bot allowlist rule for this resolved target also satisfies
    // confirmation for `Identity::Bot` (without needing a separate glance card).
    let bot_whitelisted = identity == Identity::Bot
        && !tighten
        && ctx.allow_bot_whitelist
        && crate::outbox::bot_allow::is_allowed(conn, entry.channel, &target_ref)
            .map_err(|e| format!("store: {e}"))?;
    let mut unconfirmed = None;
    let file_confirm = if bot_whitelisted {
        false
    } else if entry.file_confirm {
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
    // ※ N5: outside `Full`, another project's outbound always asks unless the owner explicitly
    // whitelisted this target in the hub-wide Bot allowlist.
    let cross_project =
        !bot_whitelisted && !ctx.full && ctx.lane_project.as_ref() != Some(&project_id);

    Ok(ResolvedTarget {
        project_id: Some(project_id),
        outbound_id: Some(outbound_id),
        target: OutboxTarget::Ref(target_ref),
        confirm_required: identity == Identity::Owner || file_confirm || tighten || cross_project,
        unconfirmed,
        strict_entry,
    })
}

/// Resolved outbound entry for deterministic script automation drafts (Issue #464).
///
/// Reuses [`load_entry`] and [`confirmed_spec_hash`] so script drafts obey the exact same
/// `spec_hash` relaxation lock as MCP `untread.send` (a retargeted repo/host/binding immediately
/// invalidates prior confirmation).
#[derive(Debug, Clone)]
pub(crate) struct ScriptOutboundResolved {
    pub identity: Identity,
    pub channel: ChannelKind,
    pub target_ref: String,
    pub confirm_required: bool,
}

/// Resolves a declared `outbound` entry for a script automation draft.
pub(crate) fn resolve_script_outbound(
    conn: &Connection,
    project_id: &ProjectId,
    file: &ProjectFile,
    spec: &OutboundSpec,
) -> Result<ScriptOutboundResolved, String> {
    let entry = load_entry(conn, project_id, file, spec).map_err(ResolveError::into_message)?;
    let outbound_id = outbound_spec_id(spec);
    let bot_whitelisted = entry.identity == Identity::Bot
        && crate::outbox::bot_allow::is_allowed(conn, entry.channel, &entry.dest.target_ref)
            .map_err(|e| format!("store: {e}"))?;
    let confirmed_ok = bot_whitelisted
        || (!entry.file_confirm
            && confirmed_spec_hash(conn, project_id, outbound_id)?.as_deref()
                == Some(&entry.hash));
    // Security bottom line:
    // - Owner sends ALWAYS require approval.
    // - Bot git comments require approval unless a dedicated bot git credential is configured
    //   (prevents auto-posting under the owner's personal `gh`/`glab` login).
    let git_missing_bot_creds = entry.identity == Identity::Bot
        && matches!(
            entry.channel,
            ChannelKind::GithubComment | ChannelKind::GitlabComment
        )
        && !crate::outbox::git_comment::has_bot_credentials(entry.channel);
    let confirm_required =
        entry.identity == Identity::Owner || !confirmed_ok || git_missing_bot_creds;
    Ok(ScriptOutboundResolved {
        identity: entry.identity,
        channel: entry.channel,
        target_ref: entry.dest.target_ref,
        confirm_required,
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
) -> Result<Option<Relaxation>, ResolveError> {
    let json: Option<String> = conn
        .query_row(
            "SELECT config_json FROM projects
             WHERE id = ?1 AND archived_at IS NULL AND config_json IS NOT NULL",
            params![project_id.0],
            |r| r.get(0),
        )
        .optional()?;
    let Some(json) = json else {
        return Ok(None);
    };
    let file: ProjectFile =
        serde_json::from_str(&json).map_err(|e| ResolveError::Invalid(e.to_string()))?;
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmOutcome {
    /// Recorded: the entry with this hash now sends without asking.
    Confirmed,
    /// The file (or a binding / source it resolves through) changed since the card was raised, or
    /// no longer asks for a relaxation: nothing recorded. The approval handler marks the card
    /// `superseded`, recording `superseded_by` when a newer pending card exists.
    Stale {
        /// Id of the current pending 「看一眼」 card when the entry still asks for a relaxation
        /// (raised now if none was pending yet); `None` when the entry was tightened, removed, or
        /// no longer resolves.
        superseded_by: Option<String>,
    },
}

/// Finds the `origin_lane` of the glance card for `(project_id, outbound_id)` (preferring the
/// matching `spec_hash`), falling back to `console:main` if no prior card exists.
fn latest_glance_lane(
    tx: &WriteTx<'_>,
    project_id: &ProjectId,
    outbound_id: &OutboundId,
    spec_hash: &str,
) -> Result<LaneId, StoreError> {
    let lane: Option<String> = tx
        .query_row(
            "SELECT origin_lane FROM approvals
             WHERE kind = 'glance'
               AND json_valid(detail)
               AND json_extract(detail, '$.what') = 'outbound_relaxation'
               AND json_extract(detail, '$.project_id') = ?1
               AND json_extract(detail, '$.outbound_id') = ?2
             ORDER BY (json_extract(detail, '$.spec_hash') = ?3) DESC, created_at DESC, rowid DESC
             LIMIT 1",
            params![project_id.0, outbound_id.0, spec_hash],
            |row| row.get(0),
        )
        .optional()?;
    Ok(lane
        .map(LaneId)
        .unwrap_or_else(|| LaneId::from(MAIN_LANE_ID)))
}

/// Records the owner's confirmation of a relaxation, called by the approval handler when the owner
/// approves its 「看一眼」 card with the card's `detail.spec_hash`. Never reachable from an agent
/// tool. Round 3 #3 / round 4 #6: re-reads `ut-project.yaml` and re-resolves the destination in
/// this same transaction, propagates [`StoreError`] rather than swallowing it as `Stale`, and when
/// the entry still asks for a relaxation under a newer hash, ensures a pending 「看一眼」 card
/// exists for the current version and returns its id in [`ConfirmOutcome::Stale::superseded_by`].
pub fn confirm_outbound(
    tx: &WriteTx<'_>,
    project_id: &ProjectId,
    outbound_id: &OutboundId,
    spec_hash: &str,
) -> Result<ConfirmOutcome, StoreError> {
    // An entry that does not resolve (unbound name, missing source) has nothing to confirm;
    // SQLite / store errors propagate instead of turning into `Stale`.
    let current = match current_relaxation(tx, project_id, outbound_id) {
        Ok(r) => r,
        Err(ResolveError::Store(e)) => return Err(e),
        Err(ResolveError::Invalid(_)) => None,
    };
    let Some(r) = current else {
        return Ok(ConfirmOutcome::Stale {
            superseded_by: None,
        });
    };
    if r.spec_hash != spec_hash {
        let origin_lane = latest_glance_lane(tx, project_id, outbound_id, spec_hash)?;
        let (new_card, _) = raise_relaxation_glance(tx, &origin_lane, &r)?;
        return Ok(ConfirmOutcome::Stale {
            superseded_by: new_card,
        });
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

/// Drops every stored `outbound_confirmed:<project_id>:*` that no longer matches a current
/// `confirm: false` bot entry in `projects.config_json` (tightened to `confirm: true`, switched to
/// `as: owner`, removed, rebound, or project archived), and marks any pending `outbound_relaxation`
/// glance card for `project_id` that no longer matches as `superseded`. Also records
/// `outbound_was_strict` when a previously confirmed entry was tightened to `confirm: true`.
///
/// Project-file sync MUST call this in the same transaction whenever `projects.config_json` is
/// written, so an entry tightened by the owner cannot be silently re-enabled if an agent later
/// flips it back to `confirm: false` (round 4 #2). Returns how many pending glance cards were
/// marked `superseded` so callers can wake [`crate::outbox::Outbox::cards_changed`].
pub fn reconcile_outbound_confirmations(
    tx: &WriteTx<'_>,
    project_id: &ProjectId,
) -> Result<usize, StoreError> {
    let prefix = format!("outbound_confirmed:{}:", project_id.0);
    // `:` (0x3A) + 1 = `;` (0x3B): exact range scan without SQL LIKE wildcard pitfalls.
    let upper = format!("outbound_confirmed:{};", project_id.0);
    let rows: Vec<(String, String)> = {
        let mut stmt =
            tx.prepare_cached("SELECT key, value_json FROM kv WHERE key >= ?1 AND key < ?2")?;
        let mapped = stmt.query_map(params![prefix, upper], |r| Ok((r.get(0)?, r.get(1)?)))?;
        mapped.collect::<Result<_, _>>()?
    };
    let pending_cards: Vec<(String, Option<String>, Option<String>)> = {
        let mut stmt = tx.prepare_cached(
            "SELECT id,
                    json_extract(detail, '$.outbound_id'),
                    json_extract(detail, '$.spec_hash')
             FROM approvals
             WHERE kind = 'glance' AND status = 'pending'
               AND json_valid(detail)
               AND json_extract(detail, '$.what') = 'outbound_relaxation'
               AND json_extract(detail, '$.project_id') = ?1",
        )?;
        let mapped = stmt.query_map(params![project_id.0], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        mapped.collect::<Result<_, _>>()?
    };
    let rejected_oids: Vec<String> = {
        let mut stmt = tx.prepare_cached(
            "SELECT DISTINCT json_extract(detail, '$.outbound_id')
             FROM approvals
             WHERE kind = 'glance' AND status = 'rejected'
               AND json_valid(detail)
               AND json_extract(detail, '$.what') = 'outbound_relaxation'
               AND json_extract(detail, '$.project_id') = ?1
               AND json_extract(detail, '$.outbound_id') IS NOT NULL",
        )?;
        let mapped = stmt.query_map(params![project_id.0], |r| r.get(0))?;
        mapped.collect::<Result<_, _>>()?
    };
    if rows.is_empty() && pending_cards.is_empty() && rejected_oids.is_empty() {
        return Ok(0);
    }

    let config_json: Option<String> = tx
        .query_row(
            "SELECT config_json FROM projects
             WHERE id = ?1 AND archived_at IS NULL AND config_json IS NOT NULL",
            params![project_id.0],
            |r| r.get(0),
        )
        .optional()?;
    let file: Option<ProjectFile> = config_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<ProjectFile>(raw).ok());

    for (key, value_json) in rows {
        let Some(oid_str) = key.strip_prefix(&prefix) else {
            continue;
        };
        let outbound_id = OutboundId(oid_str.to_owned());
        let stored_hash = serde_json::from_str::<serde_json::Value>(&value_json)
            .ok()
            .and_then(|v| v["spec_hash"].as_str().map(str::to_owned));

        let spec = file.as_ref().and_then(|f| {
            f.outbound
                .iter()
                .find(|o| outbound_spec_id(o) == &outbound_id)
        });
        let (keep, tightened_bot) = match (file.as_ref(), spec) {
            (Some(f), Some(s)) => match load_entry(tx, project_id, f, s) {
                Ok(entry) => {
                    let matches = entry.identity == Identity::Bot
                        && !entry.file_confirm
                        && stored_hash.as_deref() == Some(entry.hash.as_str());
                    let tightened = entry.identity == Identity::Bot && entry.file_confirm;
                    (matches, tightened)
                }
                Err(ResolveError::Store(e)) => return Err(e),
                Err(ResolveError::Invalid(_)) => (false, false),
            },
            _ => (false, false),
        };
        if !keep {
            tx.execute("DELETE FROM kv WHERE key = ?1", params![key])?;
            if tightened_bot {
                mark_strict_or_reset_reject(tx, project_id, &outbound_id, true)?;
            }
        }
    }

    // If a previously rejected relaxation was tightened (`confirm: true`), switched to `as: owner`,
    // removed, or edited to a different target / hash (even while staying `confirm: false` without
    // an intervening send), a later flip back to the rejected config should raise a fresh card.
    for oid_str in rejected_oids {
        let outbound_id = OutboundId(oid_str);
        let spec = file.as_ref().and_then(|f| {
            f.outbound
                .iter()
                .find(|o| outbound_spec_id(o) == &outbound_id)
        });
        match (file.as_ref(), spec) {
            (Some(f), Some(s @ OutboundSpec::Bot { confirm: false, .. })) => {
                let latest_decided: Option<(String, Option<String>)> = tx
                    .query_row(
                        "SELECT status, json_extract(detail, '$.spec_hash') FROM approvals
                         WHERE kind = 'glance' AND status != 'pending'
                           AND json_valid(detail)
                           AND json_extract(detail, '$.what') = 'outbound_relaxation'
                           AND json_extract(detail, '$.project_id') = ?1
                           AND json_extract(detail, '$.outbound_id') = ?2
                         ORDER BY COALESCE(decided_at, created_at) DESC, rowid DESC
                         LIMIT 1",
                        params![project_id.0, outbound_id.0],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                if let Some((st, Some(rejected_hash))) = latest_decided
                    && st == "rejected"
                {
                    let matches_rejected = match load_entry(tx, project_id, f, s) {
                        Ok(entry) => entry.hash == rejected_hash,
                        Err(ResolveError::Invalid(_)) => false,
                        Err(ResolveError::Store(e)) => return Err(e),
                    };
                    if !matches_rejected {
                        mark_strict_or_reset_reject(tx, project_id, &outbound_id, false)?;
                    }
                }
            }
            (_, Some(OutboundSpec::Bot { confirm: true, .. })) => {
                mark_strict_or_reset_reject(tx, project_id, &outbound_id, true)?;
            }
            _ => {
                mark_strict_or_reset_reject(tx, project_id, &outbound_id, false)?;
            }
        }
    }

    let mut superseded = 0usize;
    for (card_id, outbound_id_opt, card_hash) in &pending_cards {
        let current_hash: Option<String> = match (file.as_ref(), outbound_id_opt.as_deref()) {
            (Some(f), Some(oid_str)) => {
                let oid = OutboundId(oid_str.to_owned());
                match f.outbound.iter().find(|o| outbound_spec_id(o) == &oid) {
                    Some(s) => match load_entry(tx, project_id, f, s) {
                        Ok(entry) if entry.identity == Identity::Bot && !entry.file_confirm => {
                            Some(entry.hash)
                        }
                        Ok(_) | Err(ResolveError::Invalid(_)) => None,
                        Err(ResolveError::Store(e)) => return Err(e),
                    },
                    None => None,
                }
            }
            _ => None,
        };
        let matches = current_hash.is_some() && card_hash == &current_hash;
        if !matches {
            let replacement = current_hash.as_deref().and_then(|cur| {
                pending_cards
                    .iter()
                    .find_map(|(other_id, other_oid, other_h)| {
                        (other_id != card_id
                            && other_oid == outbound_id_opt
                            && other_h.as_deref() == Some(cur))
                        .then(|| other_id.clone())
                    })
            });
            superseded += tx.execute(
                "UPDATE approvals SET status = 'superseded', superseded_by = ?2, decided_at = ?3
                 WHERE id = ?1 AND status = 'pending'",
                params![card_id, replacement, tx.now()],
            )?;
        }
    }
    Ok(superseded)
}

/// Records that `(project_id, outbound_id)` was tightened (or removed/switched to owner) so a later
/// relaxation raises a fresh glance card even if the same `spec_hash` was rejected earlier.
fn mark_strict_or_reset_reject(
    tx: &WriteTx<'_>,
    project_id: &ProjectId,
    outbound_id: &OutboundId,
    was_strict: bool,
) -> Result<(), StoreError> {
    let key = was_strict_key(project_id, outbound_id);
    let existing_strict = tx
        .query_row(
            "SELECT value_json FROM kv WHERE key = ?1",
            params![key],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some_and(|raw| {
            serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| v.get("was_strict").and_then(|b| b.as_bool()))
                .unwrap_or(true)
        });
    let val = json!({
        "was_strict": was_strict || existing_strict,
        "after_reject": true,
    })
    .to_string();
    tx.execute(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![key, val, tx.now()],
    )?;
    Ok(())
}

/// After [`resolve_target`], in the send's transaction: remembers a strict bot entry (clearing any
/// stale confirmation for it), raises the 「看一眼」 card for an unconfirmed relaxation, and
/// reconciles any other stale confirmations for the same project (tightened, deleted, or switched
/// to `as: owner`). Returns `true` when approval cards were created or superseded so the caller
/// can wake [`crate::mcp::OutboxPort::notify_cards_changed`] after commit.
pub(crate) fn record_sighting(
    tx: &WriteTx<'_>,
    origin_lane: &LaneId,
    target: &ResolvedTarget,
) -> Result<bool, StoreError> {
    let mut cards_changed = false;
    if let Some((p, o)) = &target.strict_entry {
        mark_strict_or_reset_reject(tx, p, o, true)?;
        tx.execute("DELETE FROM kv WHERE key = ?1", params![confirm_key(p, o)])?;
    }
    if let Some(r) = &target.unconfirmed {
        let (_, changed) = raise_relaxation_glance(tx, origin_lane, r)?;
        cards_changed |= changed;
    }
    if let Some(project_id) = &target.project_id
        && reconcile_outbound_confirmations(tx, project_id)? > 0
    {
        cards_changed = true;
    }
    Ok(cards_changed)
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

/// Raises the 「看一眼」 card for an unconfirmed relaxation and returns `(card_id, cards_changed)`.
/// `card_id` is `None` when the owner already rejected this exact `spec_hash` and the entry has
/// not been tightened or changed since; `cards_changed` is `true` whenever a card was inserted or
/// an older pending card was marked `superseded`.
/// Round 3 #2, #3: the hub writes title and detail from the resolved entry (channel, live display
/// name, what changed — never raw internal ids) — the agent-chosen id is only secondary; a pending
/// card for the same version is reused, and pending cards for older versions of the entry are
/// marked `superseded` with `decided_at` stamped.
pub(crate) fn raise_relaxation_glance(
    tx: &WriteTx<'_>,
    origin_lane: &LaneId,
    r: &Relaxation,
) -> Result<(Option<String>, bool), StoreError> {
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
        return Ok((Some(id.clone()), false));
    }

    let strict_key = was_strict_key(&r.project_id, &r.outbound_id);
    let strict_raw: Option<String> = tx
        .query_row(
            "SELECT value_json FROM kv WHERE key = ?1",
            params![strict_key],
            |row| row.get(0),
        )
        .optional()?;
    let (was_strict, after_reject) = match strict_raw.as_deref() {
        Some(raw) => {
            let v = serde_json::from_str::<serde_json::Value>(raw).ok();
            let ws = v
                .as_ref()
                .and_then(|v| v.get("was_strict").and_then(|b| b.as_bool()))
                .unwrap_or(true);
            let ar = v
                .as_ref()
                .and_then(|v| v.get("after_reject").and_then(|b| b.as_bool()))
                .unwrap_or(false);
            (ws, ar)
        }
        None => (false, false),
    };

    // If the latest decided glance card for this entry was rejected on the exact same `spec_hash`
    // (and no tightening / removal happened since), do not spam a duplicate card on every send;
    // outbound sends keep requiring per-message confirmation.
    let latest_decided: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT status, json_extract(detail, '$.spec_hash') FROM approvals
             WHERE kind = 'glance' AND status != 'pending'
               AND json_valid(detail)
               AND json_extract(detail, '$.what') = 'outbound_relaxation'
               AND json_extract(detail, '$.project_id') = ?1
               AND json_extract(detail, '$.outbound_id') = ?2
             ORDER BY COALESCE(decided_at, created_at) DESC, rowid DESC
             LIMIT 1",
            params![r.project_id.0, r.outbound_id.0],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if !after_reject
        && matches!(
            latest_decided.as_ref(),
            Some((st, Some(h))) if st == "rejected" && h == &r.spec_hash
        )
    {
        let mut superseded = 0usize;
        for (old, _) in &pending {
            superseded += tx.execute(
                "UPDATE approvals SET status = 'superseded', superseded_by = NULL, decided_at = ?2
                 WHERE id = ?1 AND status = 'pending'",
                params![old, tx.now()],
            )?;
        }
        return Ok((None, superseded > 0));
    }

    let confirmed_before = confirmed_spec_hash(tx, &r.project_id, &r.outbound_id)
        .ok()
        .flatten()
        .is_some();
    let (change, change_text) = if was_strict {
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
        "ut-project.yaml 要让机器人发到{label}「{}」时不再逐条确认。{change_text}。\
         确认前这个渠道的机器人外发仍逐条要确认。条目 id：{}",
        r.dest.display, r.outbound_id.0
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
    let now = tx.now();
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
                "change": change,
                "project_id": r.project_id.0,
                "outbound_id": r.outbound_id.0,
                "spec_hash": r.spec_hash,
            })
            .to_string(),
            serde_json::to_string(&options).unwrap_or_else(|_| "[]".to_owned()),
            now,
        ],
    )?;
    for (old, _) in &pending {
        tx.execute(
            "UPDATE approvals SET status = 'superseded', superseded_by = ?1, decided_at = ?3
             WHERE id = ?2 AND status = 'pending'",
            params![id, old, now],
        )?;
    }
    if after_reject {
        if was_strict {
            tx.execute(
                "UPDATE kv SET value_json = ?2, updated_at = ?3 WHERE key = ?1",
                params![
                    strict_key,
                    json!({ "was_strict": true, "after_reject": false }).to_string(),
                    now
                ],
            )?;
        } else {
            tx.execute("DELETE FROM kv WHERE key = ?1", params![strict_key])?;
        }
    }
    Ok((Some(id), true))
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
            Registered::Repo(source_repo(
                file,
                ChannelKind::GithubComment,
                source.0.as_str(),
            )?),
        ),
        ChannelSpec::GitlabComment { source } => (
            ChannelKind::GitlabComment,
            Registered::Repo(source_repo(
                file,
                ChannelKind::GitlabComment,
                source.0.as_str(),
            )?),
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
            Registered::Repo(source_repo(
                file,
                ChannelKind::GithubComment,
                source.0.as_str(),
            )?),
        ),
        BotChannelSpec::GitlabComment { source } => (
            ChannelKind::GitlabComment,
            Registered::Repo(source_repo(
                file,
                ChannelKind::GitlabComment,
                source.0.as_str(),
            )?),
        ),
    })
}

/// Normalizes and validates a GitLab `host` field (`None` / blank → `gitlab.com`; strips optional
/// `http://` or `https://` scheme and at most one trailing `/`, and ASCII-lowercases). Accepts
/// only `host[:port]` (hostname / IPv4 / bracketed IPv6, optional valid port 1–65535; no `/`,
/// `?`, `#`, `@`, or whitespace) so `host` and `project` cannot collide in `{host}/{project}`
/// (round 4 #3 & follow-up).
pub(crate) fn normalize_gitlab_host(host: Option<&str>) -> Result<String, String> {
    let Some(raw) = host.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok("gitlab.com".to_owned());
    };
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "invalid gitlab host `{raw}`: expected host[:port] without whitespace"
        ));
    }
    let lower = raw.to_ascii_lowercase();
    let no_scheme = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .unwrap_or(&lower);
    let clean = no_scheme.strip_suffix('/').unwrap_or(no_scheme);
    if clean.is_empty()
        || clean
            .chars()
            .any(|c| matches!(c, '/' | '?' | '#' | '@' | '\\'))
    {
        return Err(format!(
            "invalid gitlab host `{raw}`: expected host[:port] without path, query, fragment, or userinfo"
        ));
    }
    let valid_port = |p: &str| {
        !p.is_empty()
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u16>().is_ok_and(|n| n > 0)
    };
    if let Some(after_open) = clean.strip_prefix('[') {
        let Some((addr, rest)) = after_open.split_once(']') else {
            return Err(format!(
                "invalid gitlab host `{raw}`: unclosed IPv6 literal"
            ));
        };
        if addr.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(format!("invalid gitlab host `{raw}`: invalid IPv6 address"));
        }
        if !rest.is_empty() && !rest.strip_prefix(':').is_some_and(valid_port) {
            return Err(format!("invalid gitlab host `{raw}`: invalid port"));
        }
        return Ok(clean.to_owned());
    }
    let (host_part, port_part) = match clean.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (clean, None),
    };
    if let Some(p) = port_part
        && !valid_port(p)
    {
        return Err(format!("invalid gitlab host `{raw}`: invalid port"));
    }
    let host_ok = !host_part.is_empty()
        && host_part.len() <= 253
        && host_part
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && host_part
            .split('.')
            .all(|label| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-'));
    if !host_ok {
        return Err(format!("invalid gitlab host `{raw}`: expected host[:port]"));
    }
    Ok(clean.to_owned())
}

/// Validates a config identifier (`outbound[].id`, `sources[].id`) so it cannot inject control
/// characters or Feishu internal-id-shaped tokens into public project files or approval cards.
pub(crate) fn validate_safe_config_id(label: &str, id: &str) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err(format!("{label} is empty"));
    }
    if id.chars().any(char::is_control) {
        return Err(format!("{label} `{id}` contains control characters"));
    }
    let has_internal_id = crate::config::looks_like_internal_id(id)
        || crate::feishu::internal_id::contains_internal_id(id)
        || id.split('-').any(|seg| {
            crate::config::looks_like_internal_id(seg)
                || crate::feishu::internal_id::contains_internal_id(seg)
        });
    if has_internal_id {
        return Err(format!(
            "{label} `{id}` must not look like an internal id (this file may be public)"
        ));
    }
    Ok(())
}

/// Validates a GitHub `owner/name` repo string: rejects control characters, internal-id-shaped
/// tokens, whitespace, `?`, `#`, `@`, `\`, and requires exactly two non-empty path segments
/// (not `.` or `..`).
pub(crate) fn validate_github_repo(repo: &str) -> Result<String, String> {
    if repo.chars().any(char::is_control) {
        return Err(format!(
            "invalid github repo `{repo}`: contains control characters"
        ));
    }
    let trimmed = repo.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '?' | '#' | '@' | '\\'))
    {
        return Err(format!(
            "invalid github repo `{repo}`: must be `owner/name`"
        ));
    }
    if crate::config::looks_like_internal_id(trimmed)
        || crate::feishu::internal_id::contains_internal_id(trimmed)
    {
        return Err(format!(
            "invalid github repo `{repo}`: must not look like an internal id"
        ));
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    if segments.len() != 2
        || segments
            .iter()
            .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(format!(
            "invalid github repo `{repo}`: must be `owner/name`"
        ));
    }
    Ok(trimmed.to_owned())
}

/// Normalizes and validates a GitLab `project` path (`group/name` or `group/subgroup/name`):
/// trims whitespace and leading/trailing `/`, requires at least two non-empty segments, and
/// rejects control/whitespace characters, internal-id-shaped tokens, `?`, `#`, `@`, `\`, `.`, and
/// `..` segments.
pub(crate) fn normalize_gitlab_project(project: &str) -> Result<String, String> {
    if project.chars().any(char::is_control) {
        return Err(format!(
            "invalid gitlab project `{project}`: contains control characters"
        ));
    }
    let proj = project.trim().trim_matches('/');
    if proj.is_empty()
        || proj
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '?' | '#' | '@' | '\\'))
    {
        return Err(format!(
            "invalid gitlab project `{project}`: expected `group/name`"
        ));
    }
    if crate::config::looks_like_internal_id(proj)
        || crate::feishu::internal_id::contains_internal_id(proj)
    {
        return Err(format!(
            "invalid gitlab project `{project}`: must not look like an internal id"
        ));
    }
    let segments: Vec<&str> = proj.split('/').collect();
    if segments.len() < 2
        || segments
            .iter()
            .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(format!(
            "invalid gitlab project `{project}`: must be `group/name`"
        ));
    }
    Ok(proj.to_owned())
}

fn source_id(s: &SourceSpec) -> &str {
    match s {
        SourceSpec::Github { id, .. }
        | SourceSpec::Gitlab { id, .. }
        | SourceSpec::FeishuChat { id, .. }
        | SourceSpec::EmailLabel { id, .. } => id.0.as_str(),
    }
}

fn source_repo(file: &ProjectFile, channel: ChannelKind, source: &str) -> Result<String, String> {
    validate_safe_config_id("source id", source)?;
    let Some(spec) = file.sources.iter().find(|s| source_id(s) == source) else {
        return Err(format!("source `{source}` not found in ut-project.yaml"));
    };
    match (channel, spec) {
        (ChannelKind::GithubComment, SourceSpec::Github { repo, .. }) => validate_github_repo(repo),
        (ChannelKind::GithubComment, _) => Err(format!("source `{source}` is not a github source")),
        (ChannelKind::GitlabComment, SourceSpec::Gitlab { host, project, .. }) => {
            let norm_host = normalize_gitlab_host(host.as_deref())?;
            let proj = normalize_gitlab_project(project)
                .map_err(|_| format!("source `{source}` has an invalid gitlab project"))?;
            Ok(format!("{norm_host}/{proj}"))
        }
        (ChannelKind::GitlabComment, _) => Err(format!("source `{source}` is not a gitlab source")),
        _ => Err(format!("channel `{channel:?}` does not use a repo source")),
    }
}

fn identity_str(i: Identity) -> &'static str {
    match i {
        Identity::Owner => "owner",
        Identity::Bot => "bot",
    }
}
