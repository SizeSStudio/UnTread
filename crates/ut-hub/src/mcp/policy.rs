//! Capability matrix for `(OriginKind, SelfScope)` and `self/` privacy guards (12 §3.1, §3.2).
//!
//! "Take capabilities away rather than relying on approvals" (12 §3):
//! - `tools/list` hides tools the verified run is not allowed to call.
//! - `tools/call` enforces the exact same matrix on every invocation (defense in depth).
//! - `self/`, birth info, and natal charts (`self.yaml`, `self/`, `VOICE.md`, `studies/`, `body/`,
//!   `timeline*`, `birth*`):
//!   - `Owner` in `Client` or `Dm` (`SelfScope::Full`): full read and write.
//!   - `Owner` in `Group` or `Workbench` (`SelfScope::Item`): file name, size and an explicit
//!     `ut_summary:` field only (never a line of the body, not even a `# ` heading, ※ round 3;
//!     birth/profile files give file name and size only);
//!     whole-file reads (`self_profile`, private `memory_read`) and writes are refused.
//!   - `Job` / `System` (`SelfScope::Item`): cannot read or write whole `self/` files or profile
//!     (baseline); only `self_list` at the same item level.
//!   - Note (round 4 #7): non-`Full` callers (`Owner + Item`, `Job`, `System`) can still see file
//!     and directory names under `self/` (path and basename), so owner-private file names should not
//!     embed sensitive literals (such as birth dates, chart terms, or secret labels).
//! - Messages, cross-lane progress and the waiting list: everything only for `SelfScope::Full`;
//!   otherwise work domain / own lane (※ visibility model, review #1, #4).
//!   - `Other` (`SelfScope::None`): no access to `self/`, memory, outbox, events, messages, waiting,
//!     progress, or roles (only `untread.whoami`).
//! - ※ The venue (and so `SelfScope`) is computed once, when the token is issued
//!   (`venue_for_lane` on the lane as it is then), and frozen in the token for the run's life: a
//!   thread attached to a project mid-run keeps its issue-time venue until the next run. Accepted
//!   (round 3); the next turn's token picks up the new lane.

use std::borrow::Cow;

use rusqlite::params;
use ut_protocol::api::types::{OriginKind, SelfScope};

use super::token::{VerifiedRun, origin_to_str};
use crate::store::{Store, StoreError};

/// Maximum Unicode scalar values in a scoped summary (taken only from an explicit `ut_summary:` field).
pub const SUMMARY_MAX_CHARS: usize = 120;

/// Tool ids are the wire names in `ut-protocol` (one table shared with the node bridge, review #13).
pub use ut_protocol::mcp::McpTool as ToolId;

/// Access decision for a tool call under a verified `(OriginKind, SelfScope)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolAccess {
    /// Full access to this tool.
    Full,
    /// Restricted/scoped access (e.g., 1–2 line summary for `self_read` in group/workbench,
    /// item-level `self_list`, or work-domain-only for `memory_*` / `events_query`).
    Scoped,
    /// Tool is refused with a human-readable explanation (never containing secrets).
    Deny(&'static str),
}

impl ToolAccess {
    pub fn is_allowed(&self) -> bool {
        !matches!(self, Self::Deny(_))
    }

    pub fn grant_label(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Scoped => "item",
            Self::Deny(_) => "denied",
        }
    }
}

/// Evaluates whether a run with `(origin, scope)` may call `tool`, and at what granularity.
///
/// This is the single source of truth used by both `tools/list` filtering and `tools/call` enforcement.
pub fn evaluate_tool(origin: OriginKind, scope: SelfScope, tool: ToolId) -> ToolAccess {
    use OriginKind::{Job, Other, Owner, System};
    use SelfScope::{Full, Item, None as NoSelf};

    match tool {
        ToolId::Whoami => ToolAccess::Full,

        // Birth info, natal charts, and full self profile: ONLY owner in client or DM (`SelfScope::Full`).
        ToolId::SelfProfile => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) => ToolAccess::Deny(
                "self_profile (birth info & chart) is only readable whole in owner DM or client; in group/workbench use self_list for a brief item summary",
            ),
            (Job | System, _) => ToolAccess::Deny(
                "self_profile is denied for timer/approval/task/system runs (baseline); interjections do not upgrade a running job",
            ),
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("self_profile is not accessible outside owner sessions")
            }
        },

        // Reading a self/ document:
        // - Owner in Client/DM -> full text
        // - Owner in Group/Workbench -> capped 1-2 line summary
        // - Job/System -> denied (cannot read whole self/ files; must use self_list)
        // - Other -> denied
        ToolId::SelfRead => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) => ToolAccess::Scoped,
            (Job | System, _) => ToolAccess::Deny(
                "self_read is denied for timer/approval/task/system runs (baseline); use self_list for item-level metadata",
            ),
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("self/ is not accessible outside owner sessions")
            }
        },

        // Writing self/ or profile: ONLY owner in client or DM.
        ToolId::SelfWrite => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) => ToolAccess::Deny(
                "self_write is only allowed in owner DM or client, not in group or workbench",
            ),
            (Job | System, _) => ToolAccess::Deny(
                "self_write is denied for timer/approval/task/system runs (baseline)",
            ),
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("self_write is not accessible outside owner sessions")
            }
        },

        // Listing self/ items: Full for Owner+Full; item-level (1-2 lines) for Owner+Item, Job, System; denied for Other.
        ToolId::SelfList => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) | (Job | System, Full | Item) => ToolAccess::Scoped,
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("self_list is not accessible outside owner sessions")
            }
        },

        // Outbound send: always enqueues as `queued_unsent` (baseline 1). Denied for external users.
        ToolId::Send => match origin {
            Owner | Job | System => ToolAccess::Full,
            Other => ToolAccess::Deny("send is not available in other users' sessions"),
        },

        // Memory read/write/search: Owner+Full sees all visibilities; Owner+Item / Job / System are scoped
        // to non-private (work) docs; Other is denied.
        ToolId::MemoryRead | ToolId::MemoryWrite | ToolId::MemorySearch => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) | (Job | System, Full | Item) => ToolAccess::Scoped,
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("memory tools are not available in other users' sessions")
            }
        },

        // Long-term rules (§4.3): readable by Owner/Job/System; writable ONLY by Owner in Client/DM.
        ToolId::RulesRead => match origin {
            Owner | Job | System => ToolAccess::Full,
            Other => ToolAccess::Deny("rules_read is not available in other users' sessions"),
        },
        ToolId::RulesWrite => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) => ToolAccess::Deny("rules_write is only allowed in owner DM or client"),
            (Job | System, _) => {
                ToolAccess::Deny("rules_write is denied for timer/job/system runs")
            }
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("rules_write is not available outside owner sessions")
            }
        },

        // Own-lane progress writes and the role table carry no owner data.
        ToolId::ProgressUpdate | ToolId::RolesList => match origin {
            Owner | Job | System => ToolAccess::Full,
            Other => ToolAccess::Deny("this tool is not available in other users' sessions"),
        },

        // Messages, cross-lane progress and the waiting list can carry owner-domain content (DMs,
        // personal lanes): only `Owner + Full` sees all of it; everyone else is scoped to the work
        // domain / own lane (review #1, #4; ※ visibility model).
        ToolId::ProgressGet | ToolId::WaitingList | ToolId::MessagesSearch => {
            match (origin, scope) {
                (Owner, Full) => ToolAccess::Full,
                (Owner, Item) | (Job | System, Full | Item) => ToolAccess::Scoped,
                (Other, _) | (_, NoSelf) => {
                    ToolAccess::Deny("this tool is not available in other users' sessions")
                }
            }
        }

        // Project timeline writes: owner in DM/client may write any project; everyone else only from a
        // work-domain lane, and only that lane's own project when it has one (`exec_project_event_add`).
        ToolId::ProjectEventAdd => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) | (Job | System, Full | Item) => ToolAccess::Scoped,
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("project_event_add is not available in other users' sessions")
            }
        },

        // Events query: Owner+Full sees all domains; Owner+Item / Job / System see `work` domain only.
        ToolId::EventsQuery => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) | (Job | System, Full | Item) => ToolAccess::Scoped,
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("events_query is not available in other users' sessions")
            }
        },

        // Active work projects list carries no owner-private self/ data.
        ToolId::ProjectsList => match origin {
            Owner | Job | System => ToolAccess::Full,
            Other => ToolAccess::Deny("projects_list is not available in other users' sessions"),
        },

        // Project creation and metadata updates: owner-driven sessions only (never background
        // Job/System or other users' sessions). Projects hold work metadata, never `self/` data.
        ToolId::ProjectCreate | ToolId::ProjectUpdate => match (origin, scope) {
            (Owner, Full | Item) => ToolAccess::Full,
            (Job | System, _) => ToolAccess::Deny(
                "project_create / project_update is denied for background job/system runs; only owner sessions may create or update projects",
            ),
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("project management is not available in other users' sessions")
            }
        },

        // Thread creation & cross-thread send: owner-driven sessions only (never background Job/System,
        // preventing runaway recursive process spawning). `Full` may create personal or work project
        // threads; `Scoped` is confined to active work-domain projects/threads.
        ToolId::ThreadLaunch | ToolId::ThreadSend => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) => ToolAccess::Scoped,
            (Job | System, _) => ToolAccess::Deny(
                "thread_launch / thread_send is denied for background job/system runs; only owner-driven sessions may spawn or message threads",
            ),
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("thread control is not available in other users' sessions")
            }
        },

        // Thread inspection: Owner+Full sees all domains; Owner+Item / Job / System see work-domain only.
        ToolId::ThreadList | ToolId::ThreadRead => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) | (Job | System, Full | Item) => ToolAccess::Scoped,
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("thread inspection is not available in other users' sessions")
            }
        },

        // Five-ring companion / personal life ledgers (DESIGN §读5.1): strictly owner DM or client
        // (`Owner + Full`). Denied everywhere else (groups, workbench, jobs, timers, others).
        ToolId::LifeWorkbenchGet
        | ToolId::LifeNoteAdd
        | ToolId::BodyLogAdd
        | ToolId::OutlookSubmit
        | ToolId::OutlookRevisit
        | ToolId::ReviewSubmit
        | ToolId::SelfItemSave
        | ToolId::NoticingRecord
        | ToolId::LensCast
        | ToolId::ReadingRevisit
        | ToolId::CrosscheckCreate
        | ToolId::CrosscheckRevisit => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) => ToolAccess::Deny(
                "life / five-rings tools are only available in owner DM or client, not in group or workbench",
            ),
            (Job | System, _) => ToolAccess::Deny(
                "life / five-rings tools are denied for timer/job/system runs (DESIGN §读5.1)",
            ),
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("life / five-rings tools are not available outside owner sessions")
            }
        },

        // One-shot follow-up reminders: owner-driven sessions only (never background jobs or others).
        ToolId::FollowupSet => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) => ToolAccess::Scoped,
            (Job | System, _) => ToolAccess::Deny(
                "followup_set is denied for background job/system runs; only owner sessions may schedule follow-ups",
            ),
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("followup_set is not available outside owner sessions")
            }
        },
    }
}

/// Spellings the code treats specially. On a case-insensitive filesystem (macOS default) `Self/x`
/// and `self/x`, or `RULES.md` and `rules.md`, are the same file, so any other casing of these is
/// refused outright instead of being classified under a different name (review #2).
const PROTECTED_SEGMENTS: [&str; 16] = [
    ".git",
    "self",
    "self.yaml",
    "self.yml",
    "VOICE.md",
    "studies",
    "body",
    "private",
    "timeline",
    "timeline.md",
    "rules.md",
    "rules",
    "work",
    "projects",
    "personal",
    "journal",
];

/// Case-folds for comparisons. NFC before *and* after lowercasing (round 3 #10, round 4 #5):
/// APFS/HFS+ treat composed and decomposed spellings as one name, `ſ` (long s) folds to `s`, and
/// `to_lowercase()` can yield combining sequences that have a precomposed lowercase NFC form.
pub fn fold_path(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfc()
        .collect::<String>()
        .to_lowercase()
        .replace('ſ', "s")
        .nfc()
        .collect()
}

/// Normalizes a relative `agent-home` path. `None` for absolute paths, traversal (`..`), git
/// internals in any casing, NUL bytes, or a case variant of a protected name (see
/// [`PROTECTED_SEGMENTS`]). Runs before anything touches disk.
pub fn normalize_rel_path(raw: &str) -> Option<String> {
    let replaced = raw.trim().replace('\\', "/");
    if replaced.is_empty() || replaced.starts_with('/') || replaced.contains('\0') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => continue,
            ".." => return None,
            other => {
                let folded = fold_path(other);
                if folded == ".git" {
                    return None;
                }
                if PROTECTED_SEGMENTS
                    .iter()
                    .any(|p| fold_path(p) == folded && *p != other)
                {
                    return None;
                }
                parts.push(other);
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// `true` if `rel_path` holds owner-private data (`self/`, `VOICE.md`, `studies/`, `body/`,
/// `timeline*`, `self.yaml`/`self.yml`, `birth*`, `private/body/`). Compares case-folded.
pub fn is_private_memory_path(rel_path: &str) -> bool {
    let folded = fold_path(rel_path);
    let p = folded.trim_start_matches("./");
    let under = |dir: &str| p == dir || p.starts_with(&format!("{dir}/"));
    if p == "voice.md"
        || under("self")
        || under("studies")
        || under("body")
        || under("private/body")
    {
        return true;
    }
    p.split('/').any(|seg| {
        seg == "self.yaml"
            || seg == "self.yml"
            || seg.starts_with("timeline")
            || seg.starts_with("birth")
    })
}

/// `memory_docs.visibility` for a path (※ review #5: closed by default). Only `work/`, `projects/`
/// and `rules.md` are `work`; `personal/` and `journal/` are `personal`; everything else is `owner`.
/// Both `personal` and `owner` are readable only with `SelfScope::Full`.
pub fn memory_visibility(rel_path: &str) -> &'static str {
    if is_private_memory_path(rel_path) {
        return "owner";
    }
    let p = fold_path(rel_path);
    let under = |dir: &str| p.starts_with(&format!("{dir}/"));
    if p == "rules.md" || under("work") || under("projects") {
        "work"
    } else if under("personal") || under("journal") {
        "personal"
    } else {
        "owner"
    }
}

/// Memory visibilities (`memory_docs.visibility`) visible to a verified run.
pub fn allowed_memory_visibilities(
    origin: OriginKind,
    scope: SelfScope,
) -> &'static [&'static str] {
    match (origin, scope) {
        (OriginKind::Owner, SelfScope::Full) => &["owner", "personal", "work"],
        (OriginKind::Owner, SelfScope::Item)
        | (OriginKind::Job | OriginKind::System, SelfScope::Full | SelfScope::Item) => &["work"],
        (OriginKind::Other, _) | (_, SelfScope::None) => &[],
    }
}

/// Birth info and the natal-chart profile: `self.yaml`, `self/profile.yaml`, `birth*`. Outside
/// `SelfScope::Full` these yield only a title and byte count — never a summary (review #3).
/// `self_profile` and `self_read` both decide through this one function.
pub fn is_birth_profile_path(rel_path: &str) -> bool {
    let p = fold_path(rel_path);
    matches!(
        p.as_str(),
        "self.yaml" | "self.yml" | "self/profile.yaml" | "self/profile.yml"
    ) || p.split('/').any(|seg| seg.starts_with("birth"))
}

/// Title of an owner-private document outside `SelfScope::Full`: the file name only (※ round 3 new
/// finding 6). Never a line of the body, not even a Markdown `# ` heading, which may carry birth
/// data; the only text beyond it is an explicit [`scoped_summary`].
///
/// Reminder (round 4 #7): because non-`Full` callers can see file and directory names under
/// `self/`, owner-private file names should not contain sensitive literals.
pub fn scoped_title(rel_path: &str) -> String {
    rel_path.rsplit('/').next().unwrap_or(rel_path).to_owned()
}

/// Front-matter / YAML key the owner writes to give a scoped run "one or two sentences". A
/// dedicated key, not the generic `summary:`: machine-exported chart YAML can carry its own
/// `summary:` full of birth details (round 2, ※).
pub const SCOPED_SUMMARY_KEY: &str = "ut_summary:";

/// The "one or two sentences" a scoped run may see about an owner-private document: ONLY an
/// explicit top-level `ut_summary` string the owner wrote (YAML top level, or closed `---`…`---`
/// Markdown front matter), parsed with `serde_yaml_ng` (strips trailing `#` comments) and capped
/// to [`SUMMARY_MAX_CHARS`]. Never a cut of the body; `None` for birth/profile files (review #3,
/// round 4 #5).
pub fn scoped_summary(rel_path: &str, text: &str) -> Option<String> {
    if is_birth_profile_path(rel_path) {
        return None;
    }
    let folded = fold_path(rel_path);
    let is_yaml = folded.ends_with(".yaml") || folded.ends_with(".yml");
    let yaml_src: Cow<'_, str> = if is_yaml {
        Cow::Borrowed(text)
    } else {
        let mut lines = text.lines();
        if lines.next().map(str::trim) != Some("---") {
            return None;
        }
        let mut block = Vec::new();
        let mut closed = false;
        for line in lines {
            if line.trim() == "---" {
                closed = true;
                break;
            }
            block.push(line);
        }
        if !closed {
            return None;
        }
        Cow::Owned(block.join("\n"))
    };
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&yaml_src).ok()?;
    let key = serde_yaml_ng::Value::String(SCOPED_SUMMARY_KEY.trim_end_matches(':').to_owned());
    let value = doc.as_mapping()?.get(&key)?.as_str()?.trim();
    if value.is_empty() {
        return None;
    }
    let count = value.chars().count();
    Some(if count > SUMMARY_MAX_CHARS {
        let cut: String = value.chars().take(SUMMARY_MAX_CHARS).collect();
        format!("{cut}…")
    } else {
        value.to_owned()
    })
}

/// Appends an immutable audit row into `self_access` for any attempt to access `self/` or private data.
pub async fn record_self_access(
    store: &Store,
    run: &VerifiedRun,
    tool: &str,
    target: &str,
    grant: &str,
    reason: Option<&str>,
) -> Result<(), StoreError> {
    let run_id = run.run_id.0.clone();
    let lane = run.lane.0.clone();
    let origin = origin_to_str(run.origin_kind).to_owned();
    let tool = tool.to_owned();
    let target = target.to_owned();
    let grant = grant.to_owned();
    let reason = reason.map(str::to_owned);

    store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO self_access(ts, run_id, lane, origin_kind, tool, target, grant, reason)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![tx.now(), run_id, lane, origin, tool, target, grant, reason],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
}

/// Audits a `self/` access. A `full` / `item` grant whose audit row cannot be written is refused:
/// an unaudited read of owner data is worse than a failed call (review #6). A failed `denied` row
/// only logs, since nothing was handed out.
pub async fn audit_self_access(
    store: &Store,
    run: &VerifiedRun,
    tool: &str,
    target: &str,
    grant: &str,
    reason: Option<&str>,
) -> Result<(), String> {
    match record_self_access(store, run, tool, target, grant, reason).await {
        Ok(()) => Ok(()),
        Err(e) if grant == "denied" => {
            tracing::warn!(run_id = %run.run_id, tool, error = %e, "self_access audit write failed for a denial");
            Ok(())
        }
        Err(e) => {
            tracing::warn!(run_id = %run.run_id, tool, error = %e, "self_access audit write failed; refusing grant");
            Err(
                "refused: could not record the self/ access audit, so nothing was returned"
                    .to_owned(),
            )
        }
    }
}
