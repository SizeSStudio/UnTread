//! Deterministic 0-LLM pending-reply scanner (`ut kb pending` / `ut_pending_replies`).
//!
//! Scans canonical IM/chat artifacts (`feishu_dm`, `wechat_dm`, and optionally key active group
//! threads `feishu_chat` / `wechat_group`) strictly through the unified parameterized SQL
//! [`ScopePolicy::sql_filter`], resolves the owner's identity dynamically from `ent:person:owner`
//! (and optional env/caller hints, with zero hardcoded names or IDs), and returns conversations
//! whose latest effective message was sent by someone else and has not yet been replied to.

use std::collections::{HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::AccessScope;
use crate::policy::{ScopePolicy, ScopeTable};
use crate::search::{
    has_explicit_non_broadcast_mention, has_reply_request_signal, is_low_signal_chat_body,
    is_xml_calendar_share_without_request, is_xml_share_without_request,
};
use crate::store::{ReadPool, StoreError, normalize_epoch_secs};

const DEFAULT_LOOKBACK_DAYS: u64 = 14;
const MAX_LOOKBACK_DAYS: u64 = 365;
const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;
const MAX_SUMMARY_CHARS: usize = 200;

/// Default IM artifact kinds scanned when `include_groups` is true.
const DEFAULT_IM_KINDS_WITH_GROUPS: &[&str] = &[
    "feishu_dm",
    "wechat_dm",
    "feishu_chat",
    "wechat_group",
];

/// Direct-message artifact kinds scanned when `include_groups` is false.
const DM_ONLY_KINDS: &[&str] = &["feishu_dm", "wechat_dm"];

#[derive(Debug, Error)]
pub enum PendingError {
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Debug, Clone)]
pub struct PendingRepliesQuery {
    /// Only return conversations waiting at least this many minutes (default 0).
    pub min_age_mins: u64,
    /// Maximum items returned (clamped to `1..=100`, default 20).
    pub limit: u32,
    /// Lookback window in days (clamped to `1..=365`, default 30).
    pub lookback_days: u64,
    /// Whether to include active group chats (`feishu_chat`, `wechat_group`) where the owner
    /// participated or was explicitly mentioned (default true; always lower priority than DMs).
    pub include_groups: bool,
    /// Optional additional owner identity tokens (names, handles, IDs) for callers/tests.
    pub extra_owner_identities: Vec<String>,
    /// Optional clock override in Unix seconds for deterministic tests.
    pub now_secs: Option<i64>,
}

impl Default for PendingRepliesQuery {
    fn default() -> Self {
        Self {
            min_age_mins: 0,
            limit: DEFAULT_LIMIT,
            lookback_days: DEFAULT_LOOKBACK_DAYS,
            include_groups: true,
            extra_owner_identities: Vec::new(),
            now_secs: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingReplyItem {
    pub conversation_id: String,
    pub conversation_title: String,
    pub sender: String,
    pub last_message_summary: String,
    pub last_message_at: String,
    pub waiting_mins: i64,
    pub waiting_human: String,
    pub priority: String,
    pub source_kind: String,
    pub domain: String,
    pub artifact_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingRepliesResult {
    pub scope: String,
    pub min_age_mins: u64,
    pub lookback_days: u64,
    pub scanned_conversations: usize,
    pub total_pending: usize,
    pub items: Vec<PendingReplyItem>,
}

/// Dynamic, zero-hardcoded matcher for identifying messages sent by the KB owner.
#[derive(Debug, Clone, Default)]
struct OwnerIdentityMatcher {
    exact_lower: HashSet<String>,
    mention_names: Vec<String>,
}

impl OwnerIdentityMatcher {
    fn load(conn: &Connection, extra: &[String]) -> Self {
        let mut matcher = Self::default();
        // Generic self-referential placeholders (no personal names or IDs).
        for generic in ["me", "self", "我", "本人"] {
            matcher.exact_lower.insert(generic.to_owned());
        }

        // Load dynamic identity from canonical `ent:person:owner` entity in ut-kb.sqlite.
        if let Ok(Some((name, aliases_json))) = conn
            .query_row(
                "SELECT name, aliases_json FROM entities WHERE id = 'ent:person:owner' LIMIT 1",
                [],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
        {
            matcher.add_token(&name);
            if let Ok(aliases) = serde_json::from_str::<Vec<String>>(&aliases_json) {
                for a in aliases {
                    matcher.add_token(&a);
                }
            }
        }

        // Optional environment override (comma-separated) for instances without `ent:person:owner`.
        if let Ok(raw) = std::env::var("UT_OWNER_IDENTITIES") {
            for part in raw.split(',') {
                matcher.add_token(part);
            }
        }

        for tok in extra {
            matcher.add_token(tok);
        }

        matcher
    }

    fn add_token(&mut self, raw: &str) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let low = trimmed.to_lowercase();
        self.exact_lower.insert(low.clone());
        // Track human-readable names (not raw opaque IDs/emails) for group `@mention` checks.
        let is_opaque_id = low.starts_with("ou_")
            || low.starts_with("oc_")
            || low.starts_with("om_")
            || low.starts_with("on_")
            || low.starts_with("ent:")
            || low.contains('@');
        if !is_opaque_id && trimmed.chars().count() >= 2 && !self.mention_names.contains(&low) {
            self.mention_names.push(low);
        }
    }

    fn is_owner(&self, sender_name: &str, sender_id: Option<&str>) -> bool {
        if let Some(sid) = sender_id.map(str::trim).filter(|s| !s.is_empty())
            && self.exact_lower.contains(&sid.to_lowercase())
        {
            return true;
        }
        let name = sender_name.trim();
        if name.is_empty() {
            return false;
        }
        self.exact_lower.contains(&name.to_lowercase())
    }

    fn mentions_owner(&self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        let low = text.to_lowercase();
        self.mention_names.iter().any(|name| {
            // Require explicit `@<name>` mention in groups so casual third-party references
            // don't flood the pending list.
            low.contains(&format!("@{name}")) || low.contains(&format!("＠{name}"))
        })
    }
}

#[derive(Debug, Clone)]
struct ArtifactRow {
    id: String,
    kind: String,
    domain: String,
    title: String,
    summary: String,
    mtime_secs: i64,
}

#[derive(Debug, Clone)]
struct ParsedMessage {
    conversation_id: String,
    conversation_title: String,
    sender_name: String,
    body: String,
    ts_secs: i64,
    is_owner: bool,
    mentions_owner: bool,
    mentions_other: bool,
}

#[derive(Debug, Clone)]
struct ConversationAggregate {
    conversation_id: String,
    conversation_title: String,
    source_kind: String,
    domain: String,
    is_dm: bool,
    latest_ts_secs: i64,
    latest_artifact_id: String,
    latest_sender: String,
    latest_summary: String,
    latest_is_owner: bool,
    latest_mentions_owner: bool,
    latest_mentions_other: bool,
    owner_participated: bool,
}

/// Scans `ut-kb` read-only under `scope` and `policy` to produce a deterministic 0-LLM list
/// of conversations waiting on a reply from the owner.
pub fn pending_replies_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    query: &PendingRepliesQuery,
) -> Result<PendingRepliesResult, PendingError> {
    let conn = pool.connection()?;
    let now_secs = query.now_secs.unwrap_or_else(current_epoch_secs);
    let lookback_days = query.lookback_days.clamp(1, MAX_LOOKBACK_DAYS);
    let limit = if query.limit == 0 {
        DEFAULT_LIMIT
    } else {
        query.limit.clamp(1, MAX_LIMIT)
    } as usize;
    let cutoff_secs = now_secs.saturating_sub((lookback_days as i64).saturating_mul(86_400));

    let owner = OwnerIdentityMatcher::load(&conn, &query.extra_owner_identities);
    let kinds: &[&str] = if query.include_groups {
        DEFAULT_IM_KINDS_WITH_GROUPS
    } else {
        DM_ONLY_KINDS
    };

    // Unified parameterized ScopeFilter on `artifacts` — physically eliminates private_self,
    // feishu_dm, wechat_dm, banned_kinds, banned_domains, and banned_mount_prefixes in work_only.
    let art_f = policy.sql_filter(scope, ScopeTable::Artifacts, "a");
    let kind_marks = vec!["?"; kinds.len()].join(",");
    let mut sql_params = art_f.params;
    for k in kinds {
        sql_params.push(SqlValue::Text((*k).to_owned()));
    }
    sql_params.push(SqlValue::Integer(cutoff_secs));

    let sql = format!(
        "SELECT a.id, a.kind, a.domain, a.title, a.summary, a.mtime
         FROM artifacts a
         WHERE ({})
           AND a.lifecycle = 'canonical'
           AND a.mount_id != 'online:feishu'
           AND a.kind IN ({kind_marks})
           AND (CASE WHEN a.mtime > 100000000000 THEN a.mtime / 1000 ELSE a.mtime END) >= ?
         ORDER BY (CASE WHEN a.mtime > 100000000000 THEN a.mtime / 1000 ELSE a.mtime END) DESC, a.id DESC",
        art_f.sql
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<ArtifactRow> = stmt
        .query_map(params_from_iter(sql_params), |r| {
            let raw_mtime: i64 = r.get(5)?;
            Ok(ArtifactRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                domain: r.get(2)?,
                title: r.get(3)?,
                summary: r.get(4)?,
                mtime_secs: normalize_epoch_secs(raw_mtime),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut chunk_stmt =
        conn.prepare("SELECT raw_text FROM chunks WHERE artifact_id = ? ORDER BY ordinal ASC")?;

    let mut conversations: HashMap<String, ConversationAggregate> = HashMap::new();
    // Track which WeChat conversations have already had their newest valid day resolved.
    let mut resolved_wechat_latest: HashSet<String> = HashSet::new();

    for art in &rows {
        let is_dm = matches!(art.kind.as_str(), "feishu_dm" | "wechat_dm");
        match art.kind.as_str() {
            "feishu_dm" | "feishu_chat" => {
                let raw_text = load_artifact_text(&mut chunk_stmt, &art.id)?;
                let Some((msg, has_owner)) = parse_feishu_artifact(art, &raw_text, &owner) else {
                    continue;
                };
                update_conversation(&mut conversations, art, msg, is_dm, has_owner);
            }
            "wechat_dm" | "wechat_group" => {
                let conv_id_hint = wechat_conversation_id_from_artifact_id(&art.kind, &art.id);
                // Because rows are ordered by mtime DESC, once we have resolved the latest valid
                // day for a WeChat DM we do not need to scan older days. For groups, we may still
                // inspect earlier days only if owner_participated is not yet true.
                if let Some(ref cid) = conv_id_hint
                    && resolved_wechat_latest.contains(cid)
                    && (is_dm
                        || conversations
                            .get(cid)
                            .is_some_and(|c| c.owner_participated || c.latest_is_owner))
                {
                    continue;
                }
                let raw_text = load_artifact_text(&mut chunk_stmt, &art.id)?;
                let Some((latest_msg, day_has_owner)) =
                    parse_wechat_day_artifact(art, &raw_text, &owner)
                else {
                    continue;
                };
                let cid = latest_msg.conversation_id.clone();
                if let Some(existing) = conversations.get_mut(&cid) {
                    if day_has_owner {
                        existing.owner_participated = true;
                    }
                    if (latest_msg.ts_secs, art.id.as_str())
                        > (existing.latest_ts_secs, existing.latest_artifact_id.as_str())
                    {
                        existing.conversation_title = latest_msg.conversation_title;
                        existing.domain = art.domain.clone();
                        existing.latest_ts_secs = latest_msg.ts_secs;
                        existing.latest_artifact_id = art.id.clone();
                        existing.latest_sender = latest_msg.sender_name;
                        existing.latest_summary = truncate_chars(&latest_msg.body, MAX_SUMMARY_CHARS);
                        existing.latest_is_owner = latest_msg.is_owner;
                        existing.latest_mentions_owner = latest_msg.mentions_owner;
                        existing.latest_mentions_other = latest_msg.mentions_other;
                    }
                } else {
                    conversations.insert(
                        cid.clone(),
                        ConversationAggregate {
                            conversation_id: cid.clone(),
                            conversation_title: latest_msg.conversation_title,
                            source_kind: art.kind.clone(),
                            domain: art.domain.clone(),
                            is_dm,
                            latest_ts_secs: latest_msg.ts_secs,
                            latest_artifact_id: art.id.clone(),
                            latest_sender: latest_msg.sender_name,
                            latest_summary: truncate_chars(&latest_msg.body, MAX_SUMMARY_CHARS),
                            latest_is_owner: latest_msg.is_owner,
                            latest_mentions_owner: latest_msg.mentions_owner,
                            latest_mentions_other: latest_msg.mentions_other,
                            owner_participated: day_has_owner || latest_msg.is_owner,
                        },
                    );
                }
                resolved_wechat_latest.insert(cid);
            }
            _ => {}
        }
    }

    let scanned_conversations = conversations.len();
    let min_age_mins = query.min_age_mins;
    let mut ranked: Vec<(u8, i64, PendingReplyItem)> = Vec::new();

    for conv in conversations.into_values() {
        // Core pending invariant: latest effective message must NOT be from owner.
        if conv.latest_is_owner {
            continue;
        }
        // Filter closing pleasantries, bare stickers/media placeholders, and ultra-short
        // non-question acknowledgements from others (owner's own "收到"/"好的" already resolved
        // the thread above via `latest_is_owner`).
        if is_non_actionable_pending_message(
            &conv.latest_summary,
            conv.is_dm,
            conv.latest_mentions_owner,
        ) {
            continue;
        }
        // A group message addressed to another participant does not create a reply obligation
        // for the owner, even when the owner participated earlier in the same conversation.
        if !conv.is_dm && conv.latest_mentions_other {
            continue;
        }
        // Group chats only qualify as key pending conversations when the owner was explicitly
        // mentioned or actively participated in the thread during the lookback window.
        if !conv.is_dm && !conv.latest_mentions_owner && !conv.owner_participated {
            continue;
        }
        let waiting_secs = now_secs.saturating_sub(conv.latest_ts_secs).max(0);
        let waiting_mins = waiting_secs / 60;
        if (waiting_mins as u64) < min_age_mins {
            continue;
        }
        let (priority_rank, priority_label) = if conv.is_dm {
            (0u8, "high")
        } else {
            (1u8, "normal")
        };

        let item = PendingReplyItem {
            conversation_id: conv.conversation_id,
            conversation_title: conv.conversation_title,
            sender: conv.latest_sender,
            last_message_summary: conv.latest_summary,
            last_message_at: epoch_secs_to_utc_iso(conv.latest_ts_secs),
            waiting_mins,
            waiting_human: format_waiting_duration(waiting_mins),
            priority: priority_label.to_owned(),
            source_kind: conv.source_kind,
            domain: conv.domain,
            artifact_id: conv.latest_artifact_id,
        };

        // Defense-in-depth sentinel guard for WorkOnly scope.
        if scope == AccessScope::WorkOnly {
            let serialized = serde_json::to_string(&item).unwrap_or_default();
            if policy.contains_sentinel(&serialized) {
                continue;
            }
        }

        ranked.push((priority_rank, waiting_secs, item));
    }

    // Sort by priority (high DMs first), then longest waiting time first, then artifact_id ASC.
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.artifact_id.cmp(&b.2.artifact_id))
    });

    let total_pending = ranked.len();
    let items = ranked
        .into_iter()
        .take(limit)
        .map(|(_, _, item)| item)
        .collect();

    Ok(PendingRepliesResult {
        scope: scope.as_str().to_owned(),
        min_age_mins,
        lookback_days,
        scanned_conversations,
        total_pending,
        items,
    })
}

fn load_artifact_text(
    stmt: &mut rusqlite::Statement<'_>,
    artifact_id: &str,
) -> Result<String, rusqlite::Error> {
    let chunks: Vec<String> = stmt
        .query_map([artifact_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(chunks.join("\n"))
}

fn update_conversation(
    map: &mut HashMap<String, ConversationAggregate>,
    art: &ArtifactRow,
    msg: ParsedMessage,
    is_dm: bool,
    artifact_has_owner: bool,
) {
    if let Some(existing) = map.get_mut(&msg.conversation_id) {
        if msg.is_owner || artifact_has_owner {
            existing.owner_participated = true;
        }
        if (msg.ts_secs, art.id.as_str())
            > (existing.latest_ts_secs, existing.latest_artifact_id.as_str())
        {
            existing.conversation_title = msg.conversation_title;
            existing.domain = art.domain.clone();
            existing.latest_ts_secs = msg.ts_secs;
            existing.latest_artifact_id = art.id.clone();
            existing.latest_sender = msg.sender_name;
            existing.latest_summary = truncate_chars(&msg.body, MAX_SUMMARY_CHARS);
            existing.latest_is_owner = msg.is_owner;
            existing.latest_mentions_owner = msg.mentions_owner;
            existing.latest_mentions_other = msg.mentions_other;
        }
    } else {
        map.insert(
            msg.conversation_id.clone(),
            ConversationAggregate {
                conversation_id: msg.conversation_id,
                conversation_title: msg.conversation_title,
                source_kind: art.kind.clone(),
                domain: art.domain.clone(),
                is_dm,
                latest_ts_secs: msg.ts_secs,
                latest_artifact_id: art.id.clone(),
                latest_sender: msg.sender_name,
                latest_summary: truncate_chars(&msg.body, MAX_SUMMARY_CHARS),
                latest_is_owner: msg.is_owner,
                latest_mentions_owner: msg.mentions_owner,
                latest_mentions_other: msg.mentions_other,
                owner_participated: msg.is_owner || artifact_has_owner,
            },
        );
    }
}

/// Parses either a per-message Feishu artifact (`Chat:/Sender:/Time:` headers from
/// `feishu-user-im.py`) or a legacy multi-message transcript artifact
/// (`art:online:feishu:dm:<chat_id>` with `- [MM-DD HH:MM] Sender: text` lines).
fn parse_feishu_artifact(
    art: &ArtifactRow,
    raw_text: &str,
    owner: &OwnerIdentityMatcher,
) -> Option<(ParsedMessage, bool)> {
    if raw_text.contains("## 近期对话记录") || raw_text.contains("- 会话 ID:") {
        return parse_feishu_legacy_transcript(art, raw_text, owner);
    }
    parse_feishu_message(art, raw_text, owner).map(|m| {
        let is_owner = m.is_owner;
        (m, is_owner)
    })
}

fn parse_feishu_legacy_transcript(
    art: &ArtifactRow,
    raw_text: &str,
    owner: &OwnerIdentityMatcher,
) -> Option<(ParsedMessage, bool)> {
    let mut chat_name: Option<String> = None;
    let mut chat_id: Option<String> = None;
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut has_owner = false;

    for raw_line in raw_text.lines() {
        let trimmed = raw_line.trim();
        if let Some(rest) = trimmed.strip_prefix("# ") {
            if let Some(after_bracket) = rest.find(']').map(|i| rest[i + 1..].trim())
                && !after_bracket.is_empty()
            {
                chat_name = Some(after_bracket.to_owned());
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("- 会话 ID:") {
            if let Some(start) = rest.find('`')
                && let Some(end) = rest[start + 1..].find('`')
            {
                let cid = rest[start + 1..start + 1 + end].trim();
                if !cid.is_empty() {
                    chat_id = Some(cid.to_owned());
                }
            }
            continue;
        }
        if let Some((sender, text)) = parse_legacy_feishu_line(trimmed) {
            if is_system_sender(&sender) || is_ineffective_message(&text) {
                continue;
            }
            if owner.is_owner(&sender, None) {
                has_owner = true;
            }
            entries.push((sender, text));
        }
    }

    let (last_sender, last_body_raw) = entries.into_iter().next_back()?;
    let body = collapse_whitespace(&last_body_raw);
    if is_ineffective_message(&body) {
        return None;
    }

    let resolved_chat_id = chat_id.or_else(|| feishu_chat_id_from_artifact_id(&art.id));
    let resolved_chat_name = chat_name
        .or_else(|| feishu_chat_name_from_title(&art.title))
        .or_else(|| resolved_chat_id.clone())
        .unwrap_or_else(|| art.id.clone());
    let conv_id = format!(
        "{}:{}",
        art.kind,
        resolved_chat_id.as_deref().unwrap_or(&resolved_chat_name)
    );
    let is_owner = owner.is_owner(&last_sender, None);
    let mentions_owner = !is_owner && owner.mentions_owner(&body);
    let mentions_other = !is_owner && !mentions_owner && has_explicit_non_broadcast_mention(&body);

    Some((
        ParsedMessage {
            conversation_id: conv_id,
            conversation_title: resolved_chat_name,
            sender_name: last_sender,
            body,
            ts_secs: art.mtime_secs,
            is_owner,
            mentions_owner,
            mentions_other,
        },
        has_owner || is_owner,
    ))
}

/// Parses `- [MM-DD HH:MM] Sender: message` (also accepting `[YYYY-MM-DD HH:MM]`).
fn parse_legacy_feishu_line(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("- [")?;
    let close = rest.find(']')?;
    let ts_part = &rest[..close];
    if !ts_part.contains(':') {
        return None;
    }
    let after = rest[close + 1..].trim_start();
    let colon = after.find(':').or_else(|| after.find('：'))?;
    let sender = after[..colon].trim();
    if sender.is_empty() || sender.chars().count() > 48 {
        return None;
    }
    let sep_len = if after[colon..].starts_with('：') {
        '：'.len_utf8()
    } else {
        1
    };
    let text = after[colon + sep_len..].trim();
    Some((sender.to_owned(), text.to_owned()))
}

fn parse_feishu_message(
    art: &ArtifactRow,
    raw_text: &str,
    owner: &OwnerIdentityMatcher,
) -> Option<ParsedMessage> {
    let mut chat_name: Option<String> = None;
    let mut chat_id: Option<String> = None;
    let mut sender_name: Option<String> = None;
    let mut sender_id: Option<String> = None;
    let mut time_iso: Option<String> = None;

    let lines: Vec<&str> = raw_text.lines().collect();
    let mut body_start = 0usize;
    let mut saw_header = false;

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if saw_header {
                body_start = idx + 1;
                break;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Chat:") {
            saw_header = true;
            let (name, id) = split_trailing_parens(rest.trim());
            if !name.is_empty() {
                chat_name = Some(name);
            }
            if let Some(cid) = id {
                chat_id = Some(cid);
            }
            body_start = idx + 1;
        } else if trimmed.starts_with("Type:")
            || trimmed.starts_with("Message-ID:")
        {
            saw_header = true;
            body_start = idx + 1;
        } else if let Some(rest) = trimmed.strip_prefix("Sender:") {
            saw_header = true;
            let (name, id) = split_trailing_parens(rest.trim());
            if !name.is_empty() {
                sender_name = Some(name);
            }
            if let Some(sid) = id {
                sender_id = Some(sid);
            }
            body_start = idx + 1;
        } else if let Some(rest) = trimmed.strip_prefix("Time:") {
            saw_header = true;
            let t = rest.trim();
            if !t.is_empty() {
                time_iso = Some(t.to_owned());
            }
            body_start = idx + 1;
        } else {
            break;
        }
    }

    let body_raw = if saw_header && body_start <= lines.len() {
        lines[body_start..].join(" ")
    } else if !raw_text.trim().is_empty() {
        raw_text.to_owned()
    } else {
        art.summary.clone()
    };
    let body = collapse_whitespace(&body_raw);
    if is_ineffective_message(&body) {
        return None;
    }

    // Fallbacks from artifact ID / title / summary if headers were absent.
    let resolved_chat_id = chat_id.or_else(|| feishu_chat_id_from_artifact_id(&art.id));
    let resolved_chat_name = chat_name
        .or_else(|| feishu_chat_name_from_title(&art.title))
        .or_else(|| resolved_chat_id.clone())
        .unwrap_or_else(|| art.id.clone());

    let resolved_sender_name = sender_name
        .or_else(|| sender_from_summary(&art.summary))
        .unwrap_or_else(|| resolved_chat_name.clone());

    if is_system_sender(&resolved_sender_name) {
        return None;
    }

    let conv_id = format!(
        "{}:{}",
        art.kind,
        resolved_chat_id.as_deref().unwrap_or(&resolved_chat_name)
    );
    let ts_secs = time_iso
        .as_deref()
        .and_then(parse_iso_to_epoch_secs)
        .unwrap_or(art.mtime_secs);
    let is_owner = owner.is_owner(&resolved_sender_name, sender_id.as_deref());
    let mentions_owner = !is_owner && owner.mentions_owner(&body);
    let mentions_other = !is_owner && !mentions_owner && has_explicit_non_broadcast_mention(&body);

    Some(ParsedMessage {
        conversation_id: conv_id,
        conversation_title: resolved_chat_name,
        sender_name: resolved_sender_name,
        body,
        ts_secs,
        is_owner,
        mentions_owner,
        mentions_other,
    })
}

fn parse_wechat_day_artifact(
    art: &ArtifactRow,
    raw_text: &str,
    owner: &OwnerIdentityMatcher,
) -> Option<(ParsedMessage, bool)> {
    let mut chat_name: Option<String> = None;
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut day_has_owner = false;

    for raw_line in raw_text.lines() {
        let trimmed = raw_line.trim();
        if let Some(rest) = trimmed.strip_prefix("- 会话：").or_else(|| trimmed.strip_prefix("- 会话:")) {
            let name = rest.trim();
            if !name.is_empty() {
                chat_name = Some(name.to_owned());
            }
            continue;
        }
        if let Some((sender, text)) = parse_wechat_message_line(trimmed) {
            if is_system_sender(&sender) || is_ineffective_message(&text) {
                continue;
            }
            if owner.is_owner(&sender, None) {
                day_has_owner = true;
            }
            entries.push((sender, text));
        } else if let Some(last) = entries.last_mut()
            && !trimmed.is_empty()
            && !trimmed.starts_with("## ")
            && !trimmed.starts_with("- 分层")
            && !trimmed.starts_with("- 日期")
            && !trimmed.starts_with("- 消息数")
            && !trimmed.starts_with("- 参与人")
        {
            // Continuation line from a chunk boundary split or multi-line message.
            if !last.1.is_empty() {
                last.1.push(' ');
            }
            last.1.push_str(trimmed);
        }
    }

    let (last_sender, last_body_raw) = entries.into_iter().next_back()?;
    let body = collapse_whitespace(&last_body_raw);
    if is_ineffective_message(&body) {
        return None;
    }

    let resolved_chat_name = chat_name
        .or_else(|| bracket_prefix(&art.title))
        .unwrap_or_else(|| art.title.clone());
    let conv_id = wechat_conversation_id_from_artifact_id(&art.kind, &art.id)
        .unwrap_or_else(|| format!("{}:{resolved_chat_name}", art.kind));

    let is_owner = owner.is_owner(&last_sender, None);
    let mentions_owner = !is_owner && owner.mentions_owner(&body);
    let mentions_other = !is_owner && !mentions_owner && has_explicit_non_broadcast_mention(&body);

    Some((
        ParsedMessage {
            conversation_id: conv_id,
            conversation_title: resolved_chat_name,
            sender_name: last_sender,
            body,
            ts_secs: art.mtime_secs,
            is_owner,
            mentions_owner,
            mentions_other,
        },
        day_has_owner,
    ))
}

/// Parses a WeChat transcript line formatted as:
/// `- \`HH:MM\` · **Sender Name**: message body` (also accepting `HH:MM:SS`).
fn parse_wechat_message_line(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("- `")?;
    let tick_end = rest.find('`')?;
    let time_part = &rest[..tick_end];
    if time_part.len() < 5 || !time_part.contains(':') {
        return None;
    }
    let after_tick = rest[tick_end + 1..].trim_start();
    let after_dot = after_tick
        .strip_prefix('·')
        .or_else(|| after_tick.strip_prefix('-'))?
        .trim_start();
    let after_bold_open = after_dot.strip_prefix("**")?;
    let bold_end = after_bold_open.find("**")?;
    let sender = after_bold_open[..bold_end].trim();
    if sender.is_empty() {
        return None;
    }
    let after_bold = &after_bold_open[bold_end + 2..];
    let text = after_bold
        .strip_prefix(':')
        .or_else(|| after_bold.strip_prefix('：'))?
        .trim();
    Some((sender.to_owned(), text.to_owned()))
}

fn feishu_chat_id_from_artifact_id(artifact_id: &str) -> Option<String> {
    let parts: Vec<&str> = artifact_id.split(':').collect();
    // Pattern 1: `plugin:feishu-user-im:<chat_id>:<message_id>`
    if parts.len() >= 4 && parts[0] == "plugin" && !parts[2].trim().is_empty() {
        return Some(parts[2].trim().to_owned());
    }
    // Pattern 2: `art:online:feishu:dm:<chat_id>` or `art:online:feishu:chat:<chat_id>`
    if parts.len() >= 5
        && parts[0] == "art"
        && parts[2] == "feishu"
        && !parts[4].trim().is_empty()
    {
        return Some(parts[4].trim().to_owned());
    }
    None
}

fn wechat_conversation_id_from_artifact_id(kind: &str, artifact_id: &str) -> Option<String> {
    // Pattern: `plugin:wechat-local:<kind>:<chat_hash>:<YYYY-MM-DD>`
    let parts: Vec<&str> = artifact_id.split(':').collect();
    if parts.len() >= 5 && !parts[3].trim().is_empty() {
        return Some(format!("{kind}:{}", parts[3].trim()));
    }
    None
}

fn feishu_chat_name_from_title(title: &str) -> Option<String> {
    let t = title.trim();
    if let Some(rest) = t.strip_prefix("[私聊]") {
        let r = rest.trim();
        let name = r.split('·').next().unwrap_or(r).trim();
        if !name.is_empty() {
            return Some(name.to_owned());
        }
    }
    bracket_prefix(t)
}

fn bracket_prefix(s: &str) -> Option<String> {
    let rest = s.trim().strip_prefix('[')?;
    let end = rest.find(']')?;
    let inner = rest[..end].trim();
    if inner.is_empty() {
        None
    } else {
        Some(inner.to_owned())
    }
}

fn sender_from_summary(summary: &str) -> Option<String> {
    let trimmed = summary.trim();
    let colon = trimmed.find(':')?;
    let candidate = trimmed[..colon].trim();
    if candidate.is_empty() || candidate.chars().count() > 48 {
        return None;
    }
    Some(candidate.to_owned())
}

fn split_trailing_parens(s: &str) -> (String, Option<String>) {
    let trimmed = s.trim();
    if let Some(open) = trimmed.rfind('(')
        && trimmed.ends_with(')')
        && open > 0
    {
        let left = trimmed[..open].trim();
        let inside = trimmed[open + 1..trimmed.len() - 1].trim();
        if !inside.is_empty() {
            return (left.to_owned(), Some(inside.to_owned()));
        }
    }
    (trimmed.to_owned(), None)
}

fn is_system_sender(sender: &str) -> bool {
    let low = sender.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "" | "system" | "系统消息" | "系统通知" | "微信团队" | "文件传输助手" | "filehelper"
    )
}

fn is_ineffective_message(body: &str) -> bool {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.contains("撤回了一条消息")
        || trimmed.contains("recalled a message")
        || (trimmed.contains("拍了拍") && trimmed.starts_with("[链接]"))
        || trimmed == "[系统消息]"
    {
        return true;
    }
    false
}

fn is_pure_card_or_file_share(body: &str) -> bool {
    let low = body.trim().to_lowercase();
    if low.is_empty() || has_reply_request_signal(&low) {
        return false;
    }
    if low.starts_with("[image:") && low.find(']') == Some(low.len() - 1) {
        return true;
    }
    [
        "[文件]", "[file]", "[卡片]", "[card]", "【文件】", "【卡片】", "文件：", "文件:", "卡片：",
        "卡片:",
    ]
    .iter()
    .any(|marker| low.starts_with(marker))
        || [
            "分享了文件", "共享了文件", "发来文件", "发送了文件", "分享文件", "文件分享", "分享了卡片",
            "发送了卡片",
        ]
        .iter()
        .any(|phrase| low.contains(phrase))
}

/// Returns true when the latest incoming message from another participant is a closing pleasantry,
/// bare media/sticker placeholder, or ultra-short non-question ack that does not require a reply.
fn is_non_actionable_pending_message(body: &str, is_dm: bool, directed_to_owner: bool) -> bool {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return true;
    }

    if is_xml_calendar_share_without_request(trimmed)
        || (!is_dm && is_xml_share_without_request(trimmed))
    {
        return true;
    }
    if is_dm && is_xml_share_without_request(trimmed) {
        return false;
    }

    if !is_dm && is_pure_card_or_file_share(trimmed) {
        return true;
    }
    // A bare mention of the owner is a ping, not a closing.
    if directed_to_owner && trimmed.starts_with(['@', '＠']) && !trimmed.contains(char::is_whitespace)
    {
        return false;
    }
    let min_fact_body_chars = if is_dm { 2 } else { 4 };
    let low_signal = is_low_signal_chat_body(trimmed, &[], min_fact_body_chars);
    low_signal && (!directed_to_owner || !has_reply_request_signal(trimmed))
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn current_epoch_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn format_waiting_duration(waiting_mins: i64) -> String {
    let mins = waiting_mins.max(0);
    if mins < 60 {
        return format!("{mins}m");
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if hours < 24 {
        return if rem_mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {rem_mins}m")
        };
    }
    let days = hours / 24;
    let rem_hours = hours % 24;
    if rem_hours == 0 {
        format!("{days}d")
    } else {
        format!("{days}d {rem_hours}h")
    }
}

fn parse_iso_to_epoch_secs(iso: &str) -> Option<i64> {
    let s = iso.trim();
    if s.len() < 19 {
        return None;
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b' ') || b[13] != b':' || b[16] != b':'
    {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: i64 = s[5..7].parse().ok()?;
    let d: i64 = s[8..10].parse().ok()?;
    let hh: i64 = s[11..13].parse().ok()?;
    let mm: i64 = s[14..16].parse().ok()?;
    let ss: i64 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    let days = civil_to_days(y, m, d);
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

fn epoch_secs_to_utc_iso(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let (y, m, d) = days_to_civil(days);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

fn civil_to_days(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_to_civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::WorkOnlyRules;
    use crate::search::{contains_fact_signal, has_direct_question_signal};
    use crate::store::Store;
    use rusqlite::params;

    const NOW_SECS: i64 = 1_798_300_800; // 2026-12-26T16:00:00Z

    fn seed_pending_kb() -> (tempfile::TempDir, ReadPool, ScopePolicy) {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();

        store
            .transaction(|tx| {
                // Dynamic owner identity (fictitious)
                tx.execute(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at)
                     VALUES('ent:person:owner','person','work:main','Alex Rivera','Owner','[\"Alex\",\"林亚历\",\"usr_owner_01\"]','2026-12-26')",
                    [],
                )?;

                // 1. Feishu DM with Sam Lin: Sam sent latest msg 3h ago -> PENDING (high)
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:feishu-user-im:chat_dm_sam:msg_1','feishu_dm','external_source','work:main',NULL,'source:feishu_dm','source://feishu/dm1','[私聊] Sam Lin · Alex Rivera: 收到','Alex Rivera: 收到',?,'private_self','note','canonical','source','s1')",
                    params![NOW_SECS - 4 * 3600],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(1,'plugin:feishu-user-im:chat_dm_sam:msg_1','work:main',NULL,0,'DM','Chat: Sam Lin (chat_dm_sam)\nType: p2p\nSender: Alex Rivera (usr_owner_01)\nMessage-ID: msg_1\nTime: 2026-12-26T12:00:00Z\n\n收到',8)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:feishu-user-im:chat_dm_sam:msg_2','feishu_dm','external_source','work:main',NULL,'source:feishu_dm','source://feishu/dm2','[私聊] Sam Lin · Sam Lin: 周一评审材料发你了，方便看一下吗','Sam Lin: 周一评审材料发你了，方便看一下吗',?,'private_self','note','canonical','source','s2')",
                    params![NOW_SECS - 3 * 3600],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(2,'plugin:feishu-user-im:chat_dm_sam:msg_2','work:main',NULL,0,'DM','Chat: Sam Lin (chat_dm_sam)\nType: p2p\nSender: Sam Lin (usr_sam_02)\nMessage-ID: msg_2\nTime: 2026-12-26T13:00:00Z\n\n周一评审材料发你了，方便看一下吗',16)",
                    [],
                )?;

                // 2. Feishu DM with Taylor Wu: Owner replied last (1h ago) -> NOT pending
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:feishu-user-im:chat_dm_taylor:msg_1','feishu_dm','external_source','work:main',NULL,'source:feishu_dm','source://feishu/dm3','[私聊] Taylor Wu · Taylor Wu: 明天开会几点','Taylor Wu: 明天开会几点',?,'private_self','note','canonical','source','s3')",
                    params![NOW_SECS - 2 * 3600],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(3,'plugin:feishu-user-im:chat_dm_taylor:msg_1','work:main',NULL,0,'DM','Chat: Taylor Wu (chat_dm_taylor)\nType: p2p\nSender: Taylor Wu (usr_taylor_03)\nMessage-ID: msg_1\nTime: 2026-12-26T14:00:00Z\n\n明天开会几点',10)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:feishu-user-im:chat_dm_taylor:msg_2','feishu_dm','external_source','work:main',NULL,'source:feishu_dm','source://feishu/dm4','[私聊] Taylor Wu · 林亚历: 上午十点','林亚历: 上午十点',?,'private_self','note','canonical','source','s4')",
                    params![NOW_SECS - 3600],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(4,'plugin:feishu-user-im:chat_dm_taylor:msg_2','work:main',NULL,0,'DM','Chat: Taylor Wu (chat_dm_taylor)\nType: p2p\nSender: 林亚历 (usr_owner_01)\nMessage-ID: msg_2\nTime: 2026-12-26T15:00:00Z\n\n上午十点',10)",
                    [],
                )?;

                // 3. WeChat DM with Jordan: latest day (5h ago) ends with Jordan's msg + trailing pat noise -> PENDING (high)
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:wechat-local:wechat_dm:hash_jordan:2026-12-26','wechat_dm','external_source','personal:wechat',NULL,'source:wechat_dm','source://wechat/dm1','[Jordan] 微信私聊实录 (2026-12-26, 3条)','Jordan: 周末聚餐定哪家？',?,'private_self','note','canonical','source','s5')",
                    params![NOW_SECS - 5 * 3600],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(5,'plugin:wechat-local:wechat_dm:hash_jordan:2026-12-26','personal:wechat',NULL,0,'WC','- 会话：Jordan\n- 分层：dm\n- 日期：2026-12-26\n\n## 对话实录\n\n- `10:00` · **林亚历**: 早安\n- `11:00` · **Jordan**: 周末聚餐定哪家？\n- `11:01` · **成员**: [链接] \"Jordan\" 拍了拍 \"林亚历\"',30)",
                    [],
                )?;

                // 4. WeChat DM with Morgan: replied by owner in second chunk -> NOT pending
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:wechat-local:wechat_dm:hash_morgan:2026-12-26','wechat_dm','external_source','personal:wechat',NULL,'source:wechat_dm','source://wechat/dm2','[Morgan] 微信私聊实录 (2026-12-26, 2条)','林亚历: 好的',?,'private_self','note','canonical','source','s6')",
                    params![NOW_SECS - 2 * 3600],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(6,'plugin:wechat-local:wechat_dm:hash_morgan:2026-12-26','personal:wechat',NULL,0,'WC','- 会话：Morgan\n- 分层：dm\n\n## 对话实录\n\n- `13:00` · **Morgan**: 帮我看下合同',15)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(7,'plugin:wechat-local:wechat_dm:hash_morgan:2026-12-26','personal:wechat',NULL,1,'WC','- `14:00` · **Alex**: 好的，已确认',10)",
                    [],
                )?;

                // 5. Work Feishu group where @Alex is mentioned 45m ago -> PENDING (normal, visible in work_only!)
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:feishu-user-im:chat_grp_alpha:msg_1','feishu_chat','external_source','work:project:alpha',NULL,'source:feishu_chat','source://feishu/grp1','[Alpha Release] Casey: @Alex 发布窗口确认下','Casey: @Alex 发布窗口确认下',?,'standard','note','canonical','source','s7')",
                    params![NOW_SECS - 45 * 60],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(8,'plugin:feishu-user-im:chat_grp_alpha:msg_1','work:project:alpha',NULL,0,'GRP','Chat: Alpha Release (chat_grp_alpha)\nType: group\nSender: Casey (usr_casey_04)\nMessage-ID: msg_1\nTime: 2026-12-26T15:15:00Z\n\n@Alex 发布窗口确认下',14)",
                    [],
                )?;

                // 6. Passive work Feishu group where owner neither participated nor was mentioned -> NOT pending
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:feishu-user-im:chat_grp_lurk:msg_1','feishu_chat','external_source','work:project:beta',NULL,'source:feishu_chat','source://feishu/grp2','[Beta Broadcast] Pat: 今日构建通过','Pat: 今日构建通过',?,'standard','note','canonical','source','s8')",
                    params![NOW_SECS - 90 * 60],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(9,'plugin:feishu-user-im:chat_grp_lurk:msg_1','work:project:beta',NULL,0,'GRP','Chat: Beta Broadcast (chat_grp_lurk)\nType: group\nSender: Pat (usr_pat_05)\nMessage-ID: msg_1\nTime: 2026-12-26T14:30:00Z\n\n今日构建通过',12)",
                    [],
                )?;

                // 7. Owner participated earlier, but the latest group message addresses a third
                // party and must not become a pending reply for the owner.
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:feishu-user-im:chat_grp_third:msg_1','feishu_chat','external_source','work:project:gamma',NULL,'source:feishu_chat','source://feishu/grp3','[Gamma Review] Alex Rivera: 我已参与这个群','Alex Rivera: 我已参与这个群',?,'standard','note','canonical','source','s9')",
                    params![NOW_SECS - 3 * 3600],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(10,'plugin:feishu-user-im:chat_grp_third:msg_1','work:project:gamma',NULL,0,'GRP','Chat: Gamma Review (chat_grp_third)\nType: group\nSender: Alex Rivera (usr_owner_01)\nMessage-ID: msg_1\nTime: 2026-12-26T13:00:00Z\n\n我已参与这个群',12)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:feishu-user-im:chat_grp_third:msg_2','feishu_chat','external_source','work:project:gamma',NULL,'source:feishu_chat','source://feishu/grp4','[Gamma Review] Casey: @Taylor 这部分由你跟进，审批记录完整','Casey: @Taylor 这部分由你跟进，审批记录完整',?,'standard','note','canonical','source','s10')",
                    params![NOW_SECS - 30 * 60],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(11,'plugin:feishu-user-im:chat_grp_third:msg_2','work:project:gamma',NULL,0,'GRP','Chat: Gamma Review (chat_grp_third)\nType: group\nSender: Casey (usr_casey_04)\nMessage-ID: msg_2\nTime: 2026-12-26T15:30:00Z\n\n@Taylor 这部分由你跟进，审批记录完整',16)",
                    [],
                )?;

                Ok(())
            })
            .unwrap();
        drop(store);

        let policy = ScopePolicy {
            version: 1,
            work_only: WorkOnlyRules {
                banned_kinds: vec!["wechat_group".into()],
                offline_export_sentinels: vec!["top_secret_private_token".into()],
                ..Default::default()
            },
        };
        let pool = ReadPool::open(&db_path).unwrap();
        (dir, pool, policy)
    }

    #[test]
    fn owner_scope_identifies_pending_excludes_replied_and_sorts_by_priority_and_age() {
        let (_dir, pool, policy) = seed_pending_kb();
        let res = pending_replies_with_policy(
            &pool,
            AccessScope::Owner,
            &policy,
            &PendingRepliesQuery {
                now_secs: Some(NOW_SECS),
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(res.scope, "owner");
        assert_eq!(res.total_pending, 3);
        // Priority high DMs first (longest waiting first): Jordan (5h) -> Sam Lin (3h) -> Alpha Release group (45m)
        let titles: Vec<&str> = res
            .items
            .iter()
            .map(|i| i.conversation_title.as_str())
            .collect();
        assert_eq!(titles, vec!["Jordan", "Sam Lin", "Alpha Release"]);
        assert_eq!(res.items[0].source_kind, "wechat_dm");
        assert_eq!(res.items[0].priority, "high");
        assert_eq!(res.items[0].waiting_mins, 300);
        assert_eq!(res.items[0].waiting_human, "5h");
        assert_eq!(res.items[0].last_message_summary, "周末聚餐定哪家？");
        assert_eq!(res.items[1].source_kind, "feishu_dm");
        assert_eq!(res.items[1].waiting_mins, 180);
        assert_eq!(res.items[2].source_kind, "feishu_chat");
        assert_eq!(res.items[2].priority, "normal");
        assert_eq!(res.items[2].waiting_mins, 45);
        assert!(!titles.contains(&"Gamma Review"));
    }

    #[test]
    fn work_only_scope_physically_filters_all_private_dms_and_only_exposes_work_threads() {
        let (_dir, pool, policy) = seed_pending_kb();
        let res = pending_replies_with_policy(
            &pool,
            AccessScope::WorkOnly,
            &policy,
            &PendingRepliesQuery {
                now_secs: Some(NOW_SECS),
                ..Default::default()
            },
        )
        .unwrap();

        let serialized = serde_json::to_string(&res).unwrap();
        assert!(!serialized.contains("wechat_dm"));
        assert!(!serialized.contains("feishu_dm"));
        assert!(!serialized.contains("Jordan"));
        assert!(!serialized.contains("Sam Lin"));
        assert!(!serialized.contains("周末聚餐"));
        assert_eq!(res.items.len(), 1);
        assert_eq!(res.items[0].conversation_title, "Alpha Release");
        assert_eq!(res.items[0].source_kind, "feishu_chat");
    }

    #[test]
    fn non_sensitive_scope_also_filters_private_self_dms() {
        let (_dir, pool, policy) = seed_pending_kb();
        let res = pending_replies_with_policy(
            &pool,
            AccessScope::NonSensitive,
            &policy,
            &PendingRepliesQuery {
                now_secs: Some(NOW_SECS),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(res.items.len(), 1);
        assert_eq!(res.items[0].conversation_title, "Alpha Release");
    }

    #[test]
    fn min_age_mins_limit_and_dm_only_flags_work_deterministically() {
        let (_dir, pool, policy) = seed_pending_kb();

        // min_age_mins = 200 -> only Jordan (300m) qualifies
        let aged = pending_replies_with_policy(
            &pool,
            AccessScope::Owner,
            &policy,
            &PendingRepliesQuery {
                min_age_mins: 200,
                now_secs: Some(NOW_SECS),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(aged.total_pending, 1);
        assert_eq!(aged.items[0].conversation_title, "Jordan");

        // dm_only (include_groups = false) + limit = 1 -> Jordan only, total_pending = 2
        let dm_lim = pending_replies_with_policy(
            &pool,
            AccessScope::Owner,
            &policy,
            &PendingRepliesQuery {
                include_groups: false,
                limit: 1,
                now_secs: Some(NOW_SECS),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(dm_lim.total_pending, 2);
        assert_eq!(dm_lim.items.len(), 1);
        assert_eq!(dm_lim.items[0].conversation_title, "Jordan");
    }

    #[test]
    fn legacy_feishu_transcript_merges_with_plugin_messages_by_chat_id() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at)
                     VALUES('ent:person:owner','person','work:main','Alex Rivera','Owner','[\"林亚历\",\"usr_owner_01\"]','2026-12-26')",
                    [],
                )?;
                // Legacy transcript where Riley spoke last (10d ago)
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('art:online:feishu:dm:chat_riley_99','feishu_dm','external_source','work:main',NULL,'source:feishu_dm','source://legacy/1','[飞书私聊] Riley','Riley',?,'private_self','note','canonical','source','l1')",
                    params![NOW_SECS - 10 * 86_400],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(1,'art:online:feishu:dm:chat_riley_99','work:main',NULL,0,'DM','# [飞书私聊] Riley\n- 会话 ID: `chat_riley_99` · 隐私级: `private_self`\n\n## 近期对话记录（按时间正序）\n- [12-16 10:00] 林亚历: 早上好\n- [12-16 10:05] Riley: 预算表发你了',20)",
                    [],
                )?;
                // Newer plugin message in the SAME chat where owner replied (1d ago) -> resolves pending!
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:feishu-user-im:chat_riley_99:msg_new','feishu_dm','external_source','work:main',NULL,'source:feishu_dm','source://new/1','[私聊] Riley · 林亚历: 已确认','林亚历: 已确认',?,'private_self','note','canonical','source','l2')",
                    params![NOW_SECS - 86_400],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(2,'plugin:feishu-user-im:chat_riley_99:msg_new','work:main',NULL,0,'DM','Chat: Riley (chat_riley_99)\nType: p2p\nSender: 林亚历 (usr_owner_01)\nMessage-ID: msg_new\nTime: 2026-12-25T16:00:00Z\n\n已确认',12)",
                    [],
                )?;
                // Separate legacy transcript where Quinn spoke last and no newer reply exists -> PENDING
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('art:online:feishu:dm:chat_quinn_88','feishu_dm','external_source','work:main',NULL,'source:feishu_dm','source://legacy/2','[飞书私聊] Quinn','Quinn',?,'private_self','note','canonical','source','l3')",
                    params![NOW_SECS - 2 * 86_400],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(3,'art:online:feishu:dm:chat_quinn_88','work:main',NULL,0,'DM','# [飞书私聊] Quinn\n- 会话 ID: `chat_quinn_88` · 隐私级: `private_self`\n\n## 近期对话记录（按时间正序）\n- [12-24 11:00] 林亚历: 方案收到\n- [12-24 11:05] Quinn: 麻烦明天前给个反馈',20)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let pool = ReadPool::open(&db_path).unwrap();
        let res = pending_replies_with_policy(
            &pool,
            AccessScope::Owner,
            &ScopePolicy::default(),
            &PendingRepliesQuery {
                now_secs: Some(NOW_SECS),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(res.scanned_conversations, 2);
        assert_eq!(res.total_pending, 1);
        assert_eq!(res.items[0].conversation_title, "Quinn");
        assert_eq!(res.items[0].sender, "Quinn");
        assert_eq!(res.items[0].last_message_summary, "麻烦明天前给个反馈");
    }

    #[test]
    fn filters_static_online_feishu_mount_and_closing_pleasantry_noise() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at)
                     VALUES('ent:person:owner','person','work:main','Alex Rivera','Owner','[\"林亚历\",\"usr_owner_01\"]','2026-12-26')",
                    [],
                )?;
                // Static archive online:feishu mount must be excluded even if recent
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('art:online:feishu:dm:oc_old_1','feishu_dm','external_source','work:main',NULL,'online:feishu','source://old/1','[飞书私聊] OldContact','OldContact',?,'private_self','note','canonical','source','o1')",
                    params![NOW_SECS - 3 * 86_400],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(1,'art:online:feishu:dm:oc_old_1','work:main',NULL,0,'DM','# [飞书私聊] OldContact\n- 会话 ID: `oc_old_1`\n\n## 近期对话记录\n- [12-23 10:00] OldContact: 请问下周评审时间定了吗',20)",
                    [],
                )?;
                // Incoming pleasantry ("好的 [致敬]") must not clutter pending
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:feishu-user-im:chat_ack:m1','feishu_dm','external_source','work:main',NULL,'source:feishu_dm','source://ack/1','[私聊] AckUser · AckUser: 好的 [致敬]','AckUser: 好的 [致敬]',?,'private_self','note','canonical','source','o2')",
                    params![NOW_SECS - 3600],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(2,'plugin:feishu-user-im:chat_ack:m1','work:main',NULL,0,'DM','Chat: AckUser (chat_ack)\nType: p2p\nSender: AckUser (u_ack)\nMessage-ID: m1\nTime: 2026-12-26T15:00:00Z\n\n好的 [致敬]',8)",
                    [],
                )?;
                // Bare image placeholder must not clutter pending
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:wechat-local:wechat_dm:hash_pic:2026-12-26','wechat_dm','external_source','personal:wechat',NULL,'source:wechat_dm','source://pic/1','[PicUser] 微信私聊实录','[图片] local_id=5',?,'private_self','note','canonical','source','o3')",
                    params![NOW_SECS - 3600],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(3,'plugin:wechat-local:wechat_dm:hash_pic:2026-12-26','personal:wechat',NULL,0,'WC','- 会话：PicUser\n\n- `15:00` · **PicUser**: [图片] local_id=5',10)",
                    [],
                )?;
                // Real actionable message MUST still appear
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('plugin:feishu-user-im:chat_real:m1','feishu_dm','external_source','work:main',NULL,'source:feishu_dm','source://real/1','[私聊] RealUser · RealUser: 合同修订稿发你了，请今天确认','RealUser: 合同修订稿发你了，请今天确认',?,'private_self','note','canonical','source','o4')",
                    params![NOW_SECS - 1800],
                )?;
                tx.execute(
                    "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(4,'plugin:feishu-user-im:chat_real:m1','work:main',NULL,0,'DM','Chat: RealUser (chat_real)\nType: p2p\nSender: RealUser (u_real)\nMessage-ID: m1\nTime: 2026-12-26T15:30:00Z\n\n合同修订稿发你了，请今天确认',14)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let pool = ReadPool::open(&db_path).unwrap();
        let res = pending_replies_with_policy(
            &pool,
            AccessScope::Owner,
            &ScopePolicy::default(),
            &PendingRepliesQuery {
                now_secs: Some(NOW_SECS),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(res.total_pending, 1);
        assert_eq!(res.items[0].conversation_title, "RealUser");
    }

    #[test]
    fn pending_noise_rules_filter_closings_and_shares_but_keep_direct_requests() {
        assert!(is_non_actionable_pending_message(
            "收到 谢谢你",
            true,
            false
        ));
        assert!(!is_non_actionable_pending_message(
            "[文件] 会议纪要.pdf",
            true,
            false
        ));
        assert!(is_non_actionable_pending_message("嘿嘿嘿", true, false));

        assert!(!is_non_actionable_pending_message(
            "下周三上午十点在北门碰面？",
            true,
            false
        ));
        assert!(!is_non_actionable_pending_message(
            "项目额度获批 420 万",
            true,
            false
        ));
        assert!(!is_non_actionable_pending_message(
            "@Alex 请确认版本",
            false,
            true
        ));
        assert!(!is_non_actionable_pending_message(
            "文件发你了，方便看一下吗",
            true,
            false
        ));
    }

    #[test]
    fn explicit_mentions_distinguish_owner_from_third_party() {
        assert!(has_explicit_non_broadcast_mention("请@Beta看下"));
        assert!(has_explicit_non_broadcast_mention("＠Delta 请确认"));
        assert!(!has_explicit_non_broadcast_mention("邮件地址 fake@mailhost"));
        assert!(!has_explicit_non_broadcast_mention("@all 请大家留意"));
        assert!(!has_explicit_non_broadcast_mention("@everyone 会议开始"));
        assert!(!has_explicit_non_broadcast_mention("@所有人 请查看公告"));
    }

    #[test]
    fn xml_shares_ignore_tag_attributes_but_keep_outside_requests() {
        let calendar = r#"<calendar_share open_calendar_id="fake" open_event_id="fake" share_token="fake"> 项目同步"#;
        let file = r#"<file key="fake" name="demo.md"/>"#;
        let image = r#"<image width="2048" alt="demo?"/>"#;
        let file_request = r#"<file key="fake" name="demo.md"/> 请查看并确认"#;

        assert!(is_xml_share_without_request(calendar));
        assert!(is_xml_share_without_request(file));
        assert!(is_xml_share_without_request(image));
        assert!(!is_xml_share_without_request(file_request));
        assert!(!has_direct_question_signal(image));
        assert!(!contains_fact_signal(r#"<file key="2026" name="v2?"/>"#));
    }

    #[test]
    fn pending_share_policy_differs_between_dms_and_groups() {
        assert!(is_non_actionable_pending_message(
            r#"<calendar_share open_event_id="fake"/>"#,
            true,
            false
        ));
        assert!(!is_non_actionable_pending_message(
            r#"<file key="fake" name="demo.md"/>"#,
            true,
            false
        ));
        assert!(is_non_actionable_pending_message(
            r#"<file key="fake" name="demo.md"/>"#,
            false,
            false
        ));
        assert!(is_non_actionable_pending_message("[Image: img_fake]", false, false));
        assert!(is_non_actionable_pending_message("@Delta [强]", false, false));
        assert!(!is_non_actionable_pending_message("@Alex", false, true));
        assert!(!is_non_actionable_pending_message(
            "[Image: img_fake] 这版布局需要改",
            false,
            false
        ));
        assert!(!is_non_actionable_pending_message(
            r#"<calendar_share open_event_id="fake"/> 明天几点开始？"#,
            false,
            false
        ));
    }

    #[test]
    fn owner_ack_after_mention_is_filtered_but_substantive_mention_is_kept() {
        assert!(is_non_actionable_pending_message(
            "@Alex 收到，谢谢",
            true,
            true
        ));
        assert!(!is_non_actionable_pending_message(
            "@Alex 请确认版本",
            true,
            true
        ));
        assert!(!is_non_actionable_pending_message(
            "请@Alex确认版本",
            true,
            true
        ));
        assert!(!is_non_actionable_pending_message(
            "@Alex 预算额度已更新 420 万",
            false,
            true
        ));
    }

    #[test]
    fn shared_question_and_fact_signals_avoid_single_character_false_positives() {
        assert!(!has_direct_question_signal("这么安排没问题"));
        assert!(!has_direct_question_signal("那么先这样"));
        assert!(has_direct_question_signal("明天几点出发？"));
        assert!(!contains_fact_signal("没问题"));
        assert!(contains_fact_signal("风险问题需要今天处理"));
    }
}
