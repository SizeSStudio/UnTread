//! Capability matrix for `(OriginKind, SelfScope)` and `self/` privacy guards (12 §3.1, §3.2).
//!
//! "Take capabilities away rather than relying on approvals" (12 §3):
//! - `tools/list` hides tools the verified run is not allowed to call.
//! - `tools/call` enforces the exact same matrix on every invocation (defense in depth).
//! - `self/`, birth info, and natal charts (`self.yaml`, `self/`, `VOICE.md`, `studies/`, `body/`,
//!   `timeline*`, `birth*`):
//!   - `Owner` in `Client` or `Dm` (`SelfScope::Full`): full read and write.
//!   - `Owner` in `Group` or `Workbench` (`SelfScope::Item`): item-level / 1–2 line summary only;
//!     whole-file reads (`self_profile`, private `memory_read`) and writes are refused.
//!   - `Job` / `System` (`SelfScope::Item`): cannot read or write whole `self/` files or profile
//!     (baseline); only `self_list` item-level 1–2 line summary is available.
//!   - `Other` (`SelfScope::None`): no access to `self/`, memory, outbox, events, messages, waiting,
//!     progress, or roles (only `untread.whoami`).

use rusqlite::params;
use ut_protocol::api::types::{OriginKind, SelfScope};

use super::token::{VerifiedRun, origin_to_str};
use crate::store::{Store, StoreError};

/// Maximum number of non-empty lines returned when `self/` text is capped to a brief summary.
pub const SUMMARY_MAX_LINES: usize = 2;
/// Maximum Unicode scalar values per line in a capped summary.
pub const SUMMARY_MAX_CHARS: usize = 120;

/// Every tool exposed by the hub's `untread` MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolId {
    Whoami,
    Send,
    SelfProfile,
    SelfRead,
    SelfWrite,
    SelfList,
    MemoryRead,
    MemoryWrite,
    MemorySearch,
    RulesRead,
    RulesWrite,
    ProgressUpdate,
    ProgressGet,
    EventsQuery,
    MessagesSearch,
    WaitingList,
    RolesList,
}

impl ToolId {
    /// All tools in canonical deterministic listing order.
    pub const ALL: [ToolId; 17] = [
        Self::Whoami,
        Self::Send,
        Self::SelfProfile,
        Self::SelfRead,
        Self::SelfWrite,
        Self::SelfList,
        Self::MemoryRead,
        Self::MemoryWrite,
        Self::MemorySearch,
        Self::RulesRead,
        Self::RulesWrite,
        Self::ProgressUpdate,
        Self::ProgressGet,
        Self::EventsQuery,
        Self::MessagesSearch,
        Self::WaitingList,
        Self::RolesList,
    ];

    /// Canonical MCP tool name advertised in `tools/list`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Whoami => "untread.whoami",
            Self::Send => "untread.send",
            Self::SelfProfile => "untread.self_profile",
            Self::SelfRead => "untread.self_read",
            Self::SelfWrite => "untread.self_write",
            Self::SelfList => "untread.self_list",
            Self::MemoryRead => "untread.memory_read",
            Self::MemoryWrite => "untread.memory_write",
            Self::MemorySearch => "untread.memory_search",
            Self::RulesRead => "untread.rules_read",
            Self::RulesWrite => "untread.rules_write",
            Self::ProgressUpdate => "untread.progress_update",
            Self::ProgressGet => "untread.progress_get",
            Self::EventsQuery => "untread.events_query",
            Self::MessagesSearch => "untread.messages_search",
            Self::WaitingList => "untread.waiting_list",
            Self::RolesList => "untread.roles_list",
        }
    }

    /// Resolves either a canonical `untread.<name>` or its bare alias (e.g. `self_profile`, `send`,
    /// `progress_update`, `ut_whoami`).
    pub fn from_name(raw: &str) -> Option<Self> {
        let normalized = raw.trim();
        let bare = normalized.strip_prefix("untread.").unwrap_or(normalized);
        match bare {
            "whoami" | "ut_whoami" => Some(Self::Whoami),
            "send" => Some(Self::Send),
            "self_profile" => Some(Self::SelfProfile),
            "self_read" | "self_page" => Some(Self::SelfRead),
            "self_write" => Some(Self::SelfWrite),
            "self_list" => Some(Self::SelfList),
            "memory_read" => Some(Self::MemoryRead),
            "memory_write" => Some(Self::MemoryWrite),
            "memory_search" => Some(Self::MemorySearch),
            "rules_read" => Some(Self::RulesRead),
            "rules_write" => Some(Self::RulesWrite),
            "progress_update" => Some(Self::ProgressUpdate),
            "progress_get" => Some(Self::ProgressGet),
            "events_query" => Some(Self::EventsQuery),
            "messages_search" => Some(Self::MessagesSearch),
            "waiting_list" => Some(Self::WaitingList),
            "roles_list" => Some(Self::RolesList),
            _ => None,
        }
    }

    /// True if calls to this tool touch `self/` / birth / chart data and must be audited in `self_access`.
    pub fn is_self_tool(self) -> bool {
        matches!(
            self,
            Self::SelfProfile | Self::SelfRead | Self::SelfWrite | Self::SelfList
        )
    }
}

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
                "self_profile (birth info & chart) is only readable whole in owner DM or client; in group/workbench use untread.self_list for a brief item summary",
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
                "self_read is denied for timer/approval/task/system runs (baseline); use untread.self_list for item-level metadata",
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
            Other => ToolAccess::Deny("untread.send is not available in other users' sessions"),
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

        // Progress (§4.7), waiting list, roles list, messages search: Owner/Job/System allowed, Other denied.
        ToolId::ProgressUpdate
        | ToolId::ProgressGet
        | ToolId::WaitingList
        | ToolId::RolesList
        | ToolId::MessagesSearch => match origin {
            Owner | Job | System => ToolAccess::Full,
            Other => ToolAccess::Deny("this tool is not available in other users' sessions"),
        },

        // Events query: Owner+Full sees all domains; Owner+Item / Job / System see `work` domain only.
        ToolId::EventsQuery => match (origin, scope) {
            (Owner, Full) => ToolAccess::Full,
            (Owner, Item) | (Job | System, Full | Item) => ToolAccess::Scoped,
            (Other, _) | (_, NoSelf) => {
                ToolAccess::Deny("events_query is not available in other users' sessions")
            }
        },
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

/// Normalizes a relative `agent-home` path and returns `None` if it attempts path traversal (`..`)
/// or is absolute.
pub fn normalize_rel_path(raw: &str) -> Option<String> {
    let replaced = raw.trim().replace('\\', "/");
    if replaced.is_empty() || replaced.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => continue,
            ".." => return None,
            // Never expose git internals via memory tools.
            ".git" => return None,
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Returns `true` if `rel_path` (normalized relative to `agent-home`) holds owner-private data
/// (`self/`, `VOICE.md`, `studies/`, `body/`, `timeline*`, `self.yaml`/`self.yml`, `birth*`, `private/body/`).
pub fn is_private_memory_path(rel_path: &str) -> bool {
    let p = rel_path.trim_start_matches("./");
    if p == "VOICE.md"
        || p == "self"
        || p.starts_with("self/")
        || p == "studies"
        || p.starts_with("studies/")
        || p == "body"
        || p.starts_with("body/")
        || p == "private/body"
        || p.starts_with("private/body/")
    {
        return true;
    }
    for seg in p.split('/') {
        if seg == "self.yaml"
            || seg == "self.yml"
            || seg == "timeline"
            || seg == "timeline.md"
            || seg.starts_with("birth")
        {
            return true;
        }
    }
    false
}

/// Formats owner-private text according to `SelfScope` / `ToolAccess`:
/// - `Full`: unchanged text.
/// - `Scoped`: at most [`SUMMARY_MAX_LINES`] non-empty content lines, each capped to
///   [`SUMMARY_MAX_CHARS`] chars, with a trailing note if truncated.
/// - `Deny`: empty string.
pub fn cap_self_summary(access: &ToolAccess, text: &str) -> String {
    match access {
        ToolAccess::Full => text.to_owned(),
        ToolAccess::Deny(_) => String::new(),
        ToolAccess::Scoped => {
            let lines: Vec<&str> = text
                .lines()
                .map(str::trim)
                .filter(|l| {
                    !l.is_empty()
                        && !l.chars().all(|c| c == '#' || c.is_whitespace())
                        && *l != "---"
                })
                .collect();
            let mut truncated = lines.len() > SUMMARY_MAX_LINES;
            let mut head: Vec<String> = Vec::with_capacity(SUMMARY_MAX_LINES);
            for line in lines.iter().take(SUMMARY_MAX_LINES) {
                let count = line.chars().count();
                if count > SUMMARY_MAX_CHARS {
                    truncated = true;
                    let cut: String = line.chars().take(SUMMARY_MAX_CHARS).collect();
                    head.push(format!("{cut}…"));
                } else {
                    head.push((*line).to_owned());
                }
            }
            if truncated {
                head.push("（只给一两句：这一轮读不了整份）".to_owned());
            }
            head.join("\n")
        }
    }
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
