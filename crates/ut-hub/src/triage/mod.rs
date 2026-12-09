//! Triage: turn pending channel messages into「我会去追的事」(events), 12 §6 / S11.
//!
//! The model call is not made here: the `triage` role in `roles.yaml` names an agent (12 §2.1), and the hub
//! hands it a one-shot prompt through [`TriageAgent`] (hub-core implements it over a node; tests use a
//! scripted fake). Everything around the call is deterministic and enforces §6 regardless of the model:
//!
//! 1. 回过的不提醒 — [`answered_by`] is the one rule, used live, by [`close_answered`] and by the offline
//!    evaluation: a *direct* reply (Feishu `parent_id`) always counts; the softer signals (one-to-one chat,
//!    same topic or reply chain, an exact @ of the asker) count only while the asker has not spoken again
//!    after the owner. An event closes only on an owner reply later than its *last* message; owner replies
//!    that only arrived by backfill after a reconnect count the same.
//! 2. 不出现内部 ID — the model only ever sees names (ids are replaced before the prompt), and every summary
//!    is scrubbed again on the way into the db and into the digest.
//! 3. 闲聊不立事、粒度合理 — the prompt asks for events at "would I chase this" granularity; a message can
//!    belong to one event only. The owner's own words in those chats (DM replies included) are context.
//! 4. 只写确实发生的 — an event must cite messages of this batch; citations outside it are dropped, an
//!    event with none left is dropped. The digest is built only from stored events and says which chats and
//!    people were read.
//!
//! What the model leaves out is not trusted blindly either: a message that @-mentions the owner, or a
//! question in a one-to-one chat, gets at least a `watch` event unless the owner already answered it.
//! A failing model is retried with backoff; a batch that keeps failing is halved until the message that
//! breaks it is found, logged and skipped, so it cannot block everything after it.

pub mod eval;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{info, warn};
use ut_protocol::api::types::RoleName;

use crate::config::roles::{ResolvedRole, RolesHandle};
use crate::feishu::internal_id::replace_internal_ids;
use crate::feishu::openapi::BoxFut;
use crate::store::{Store, StoreError, WriteTx};

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum TriageError {
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The agent could not be reached or failed; messages stay pending for the next pass.
    #[error("triage agent failed: {0}")]
    Agent(String),
    /// The agent answered something that is not the expected JSON; messages stay pending.
    #[error("triage output unreadable: {0}")]
    Output(String),
}

impl From<rusqlite::Error> for TriageError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(StoreError::Sqlite(e))
    }
}

/// One-shot call to the agent the `triage` role points at (no tools, empty cwd, 12 §3.1).
pub trait TriageAgent: Send + Sync {
    fn run<'a>(
        &'a self,
        role: &'a ResolvedRole,
        prompt: &'a str,
    ) -> BoxFut<'a, Result<String, TriageError>>;
}

/// `events.kind`.
pub const KINDS: &[&str] = &[
    "ask",
    "decision",
    "commitment",
    "progress",
    "risk",
    "deadline",
    "info",
];
/// `events.level`, lowest to highest.
pub const LEVELS: &[&str] = &["fyi", "watch", "reply", "decide"];

/// One message as the "answered" rule sees it. Refs are opaque (Feishu ids live, names in the offline
/// evaluation); nothing here reaches a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMsg {
    pub msg_ref: String,
    pub chat_ref: String,
    pub sender_ref: String,
    pub ts: i64,
    pub from_owner: bool,
    /// One-to-one chat.
    pub p2p: bool,
    /// Directly replies to this message (Feishu `parent_id`).
    pub parent_ref: Option<String>,
    /// Root of its reply chain (`root_id`).
    pub root_ref: Option<String>,
    /// Topic (`thread_id`, `omt_…`).
    pub thread_ref: Option<String>,
    /// Who it @-mentions (refs, exact).
    pub mentions: Vec<String>,
}

/// Did owner message `o` answer `x`? `chat` holds the messages of that chat seen so far (any order).
///
/// - A direct reply to `x` always counts.
/// - Replying in `x`'s chain or topic, writing in a one-to-one chat, or @-ing `x`'s sender counts only if
///   the asker has not said anything in that chat after `o` (speaking again means it is not settled).
/// - Merely speaking later in a busy group never counts.
pub fn answered_by(o: &ChatMsg, x: &ChatMsg, chat: &[ChatMsg]) -> bool {
    if !o.from_owner || x.from_owner || o.chat_ref != x.chat_ref || o.ts <= x.ts {
        return false;
    }
    if o.parent_ref.as_deref() == Some(x.msg_ref.as_str()) {
        return true;
    }
    let same_chain = o.root_ref.as_deref() == Some(x.msg_ref.as_str())
        || (x.root_ref.is_some() && o.root_ref == x.root_ref);
    let same_topic = x.thread_ref.is_some() && o.thread_ref == x.thread_ref;
    let soft = same_chain || same_topic || x.p2p || o.mentions.contains(&x.sender_ref);
    soft && !chat
        .iter()
        .any(|f| f.chat_ref == x.chat_ref && f.sender_ref == x.sender_ref && f.ts > o.ts)
}

/// The owner answered `x` at some point in `chat`.
pub fn owner_replied(x: &ChatMsg, chat: &[ChatMsg]) -> bool {
    chat.iter().any(|o| answered_by(o, x, chat))
}

/// An event is answered only by an owner message later than its last message that answers one of them.
pub fn event_answered(event: &[&ChatMsg], chat: &[ChatMsg]) -> bool {
    let Some(last) = event.iter().map(|m| m.ts).max() else {
        return false;
    };
    chat.iter()
        .filter(|o| o.from_owner && o.ts > last)
        .any(|o| event.iter().any(|x| answered_by(o, x, chat)))
}

/// A message in the batch: what the rule needs, plus names for the prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchMessage {
    /// `messages.id` (0 in offline evaluation).
    pub row: i64,
    pub msg: ChatMsg,
    pub chat: String,
    pub sender: String,
    pub text: String,
    /// @-mentions the owner.
    pub mentions_owner: bool,
    /// The owner answered it already ([`owner_replied`]).
    pub owner_replied_after: bool,
    /// Not pending itself: an owner message from the same chats, shown as context only.
    pub context_only: bool,
}

/// A validated event, indices into the batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedEvent {
    pub msgs: Vec<usize>,
    pub kind: String,
    pub level: String,
    pub summary: String,
    pub domain: String,
    /// Raised by the code's floor, not by the model.
    pub floor: bool,
}

#[derive(Debug, Deserialize)]
struct RawOutput {
    #[serde(default)]
    events: Vec<RawEvent>,
}

#[derive(Debug, Deserialize)]
struct RawEvent {
    #[serde(default)]
    msgs: Vec<Value>,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    level: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    domain: String,
}

const SUMMARY_MAX: usize = 200;

fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// Builds the one-shot prompt. Names only; message numbers are the only handles.
pub fn build_prompt(batch: &[BatchMessage], tz_offset_min: i32) -> String {
    let mut p = String::from(
        "你在帮本人分拣新消息，挑出「本人会去追的事」。只输出一个 JSON 对象，不要别的文字。\n\
         规则：\n\
         - 闲聊、玩笑、寒暄、表情、没向任何人要任何东西的话：不立事。\n\
         - 粒度按「本人会去追的一件事」：同一人连发的几条碎片、同一话题的来回合成一件；一封日报只挑值得追的点，最多 3 件。\n\
         - 标了「本人已在后面回过」的，除非还明显欠着什么，不要立成 reply / decide。\n\
         - 标了「本人」的消息是本人发的，只作上下文，不要放进事件。\n\
         - summary 只写消息里确实发生的事，用消息里出现的名字称呼人和群，不要编造、不要推测、不要写编号以外的标识。\n\
         - msgs 只能用下面方括号里的编号。\n\
         输出格式：{\"events\":[{\"msgs\":[编号…],\"kind\":\"ask|decision|commitment|progress|risk|deadline|info\",\
         \"level\":\"fyi|watch|reply|decide\",\"summary\":\"…\",\"domain\":\"work|personal\"}]}\n\n消息：\n",
    );
    for (i, m) in batch.iter().enumerate() {
        let who = if m.msg.from_owner {
            "本人".to_owned()
        } else {
            m.sender.clone()
        };
        let note = if !m.msg.from_owner && m.owner_replied_after {
            "（本人已在后面回过）"
        } else {
            ""
        };
        let _ = writeln!(
            p,
            "[{i}] {} {} / {who}{note}：{}",
            clock(m.msg.ts, tz_offset_min),
            m.chat,
            m.text.replace('\n', " ")
        );
    }
    p
}

/// `MM-DD HH:MM` at a fixed offset (the instance's timezone, default UTC+8 ※).
pub fn clock(ts_ms: i64, tz_offset_min: i32) -> String {
    let t = ts_ms.div_euclid(1000) + i64::from(tz_offset_min) * 60;
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{m:02}-{d:02} {:02}:{:02}", secs / 3600, secs % 3600 / 60)
}

/// The JSON object in an answer that may carry code fences or a sentence around it.
fn json_object(answer: &str) -> Option<&str> {
    let start = answer.find('{')?;
    let end = answer.rfind('}')?;
    (end > start).then(|| &answer[start..=end])
}

/// Model's level → ours. Case and spacing do not matter; anything unrecognised goes *up* to `reply`
/// (a level we cannot read must not silence a message as `fyi`).
pub fn normalize_level(raw: &str) -> &'static str {
    let l = raw.trim().to_ascii_lowercase();
    match l.as_str() {
        "fyi" | "info" | "low" => "fyi",
        "watch" | "medium" | "normal" => "watch",
        "reply" | "respond" | "high" => "reply",
        "decide" | "decision" | "urgent" | "critical" => "decide",
        _ => "reply",
    }
}

fn normalize_kind(raw: &str) -> String {
    let k = raw.trim().to_ascii_lowercase();
    if KINDS.contains(&k.as_str()) {
        k
    } else {
        "info".to_owned()
    }
}

/// Parses and enforces the rules the model may have bent. `resolve` maps an internal id to a name.
pub fn validate(
    answer: &str,
    batch: &[BatchMessage],
    mut resolve: impl FnMut(&str) -> Option<String>,
) -> Result<Vec<ProposedEvent>, TriageError> {
    let raw: RawOutput = serde_json::from_str(
        json_object(answer).ok_or_else(|| TriageError::Output("no JSON object".into()))?,
    )
    .map_err(|e| TriageError::Output(e.to_string()))?;
    let mut used: HashSet<usize> = HashSet::new();
    let mut out = Vec::new();
    for e in raw.events {
        let mut msgs: Vec<usize> = e
            .msgs
            .iter()
            .filter_map(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
            })
            .filter_map(|i| usize::try_from(i).ok())
            // Only real messages of this batch, not the owner's, each in at most one event.
            .filter(|i| batch.get(*i).is_some_and(|m| !m.msg.from_owner))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|i| !used.contains(i))
            .collect();
        msgs.sort_unstable();
        if msgs.is_empty() {
            continue;
        }
        used.extend(&msgs);
        let domain = if e.domain.trim().eq_ignore_ascii_case("personal") {
            "personal"
        } else {
            "work"
        }
        .to_owned();
        let mut summary = replace_internal_ids(e.summary.trim(), &mut resolve, "（未解析的对象）");
        if summary.trim().is_empty() {
            // Fall back to what was said, not to anything inferred.
            summary = said(&batch[msgs[0]]);
        }
        out.push(ProposedEvent {
            msgs,
            kind: normalize_kind(&e.kind),
            level: normalize_level(&e.level).to_owned(),
            summary: truncate_chars(summary.trim(), SUMMARY_MAX),
            domain,
            floor: false,
        });
    }
    Ok(out)
}

/// "Sender: first words" — the factual fallback summary.
fn said(m: &BatchMessage) -> String {
    format!("{}：{}", m.sender, truncate_chars(&m.text, 60))
}

/// A question in so many words (question mark, or a trailing 吗 / 呢).
fn looks_like_question(text: &str) -> bool {
    let t = text.trim_end_matches(|c: char| c.is_whitespace() || "。.!！~～".contains(c));
    text.contains('?') || text.contains('？') || t.ends_with('吗') || t.ends_with('呢')
}

/// Must not be lost to a model that skipped it: @ the owner, or a question in a one-to-one chat.
fn needs_floor(m: &BatchMessage) -> bool {
    !m.msg.from_owner
        && !m.context_only
        && !m.owner_replied_after
        && (m.mentions_owner || (m.msg.p2p && looks_like_question(&m.text)))
}

/// Model events, validated, plus the code's floor, each with "already answered" decided by
/// [`event_answered`] over `chat` (the batch's chats as far as we have seen them).
pub fn propose(
    answer: Option<&str>,
    batch: &[BatchMessage],
    chat: &[ChatMsg],
    resolve: impl FnMut(&str) -> Option<String>,
) -> Result<Vec<(ProposedEvent, bool)>, TriageError> {
    let mut events = match answer {
        Some(a) => validate(a, batch, resolve)?,
        None => vec![],
    };
    let covered: HashSet<usize> = events.iter().flat_map(|e| e.msgs.clone()).collect();
    for (i, m) in batch.iter().enumerate() {
        if !covered.contains(&i) && needs_floor(m) {
            events.push(ProposedEvent {
                msgs: vec![i],
                kind: "ask".into(),
                level: "watch".into(),
                summary: said(m),
                domain: "work".into(),
                floor: true,
            });
        }
    }
    Ok(events
        .into_iter()
        .map(|e| {
            let msgs: Vec<&ChatMsg> = e.msgs.iter().map(|i| &batch[*i].msg).collect();
            let answered = event_answered(&msgs, chat);
            (e, answered)
        })
        .collect())
}

#[derive(Debug, Clone)]
pub struct TriageConfig {
    /// Pending messages per model call ※.
    pub batch: usize,
    /// Instance timezone for clock times in the prompt and digest ※ (UTC+8).
    pub tz_offset_min: i32,
    /// The owner's Feishu ref (for "@ the owner"); `None` falls back to the sender of owner messages.
    pub owner_ref: Option<String>,
    /// Model failures in a row before the batch is halved ※.
    pub max_failures: u32,
    /// First wait after a model failure; doubles per failure up to `max_backoff` ※.
    pub backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for TriageConfig {
    fn default() -> Self {
        Self {
            batch: 50,
            tz_offset_min: 8 * 60,
            owner_ref: None,
            max_failures: 3,
            backoff: Duration::from_secs(30),
            max_backoff: Duration::from_secs(30 * 60),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriageReport {
    pub messages: usize,
    pub events_open: usize,
    /// Created already `done` because the owner had replied, or closed this pass by an owner reply.
    pub events_done: usize,
    /// Of `events_open`, raised by the floor rather than the model.
    pub events_floor: usize,
    pub skipped: usize,
    /// Not run: waiting out the backoff after a model failure.
    pub deferred: bool,
    /// Messages given up on after the model kept failing on them alone.
    pub gave_up: usize,
}

/// Retry state across passes.
#[derive(Debug)]
struct Failures {
    in_a_row: u32,
    next_try: Option<Instant>,
    /// Current batch size: halved while a batch keeps failing, doubled back up on each success.
    size: usize,
}

pub struct Triage {
    store: Store,
    agent: std::sync::Arc<dyn TriageAgent>,
    roles: RolesHandle,
    pub cfg: TriageConfig,
    failures: Mutex<Failures>,
}

/// Name for an internal id from the `names` cache.
fn lookup_name(conn: &rusqlite::Connection, kind: &str, id: &str) -> Option<String> {
    conn.prepare_cached("SELECT display FROM names WHERE kind = ?1 AND ref = ?2")
        .ok()?
        .query_row([kind, id], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
}

fn lookup_any(conn: &rusqlite::Connection, id: &str) -> Option<String> {
    conn.prepare_cached("SELECT display FROM names WHERE ref = ?1 LIMIT 1")
        .ok()?
        .query_row([id], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
}

const MSG_COLS: &str = "id, msg_ref, chat_ref, sender_ref, sender_kind, ts,
    json_extract(media_json, '$.chat_type'), parent_ref, root_ref, thread_ref, mention_refs, text, triage_status";

struct Row {
    id: i64,
    msg: ChatMsg,
    text: String,
    pending: bool,
}

fn read_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let mentions: Option<String> = r.get(10)?;
    let chat_type: Option<String> = r.get(6)?;
    let status: String = r.get(12)?;
    Ok(Row {
        id: r.get(0)?,
        msg: ChatMsg {
            msg_ref: r.get(1)?,
            chat_ref: r.get(2)?,
            sender_ref: r.get(3)?,
            from_owner: r.get::<_, String>(4)? == "owner",
            ts: r.get(5)?,
            p2p: chat_type.as_deref() == Some("p2p"),
            parent_ref: r.get(7)?,
            root_ref: r.get(8)?,
            thread_ref: r.get(9)?,
            mentions: mentions
                .and_then(|m| serde_json::from_str(&m).ok())
                .unwrap_or_default(),
        },
        text: r.get(11)?,
        pending: status == "pending",
    })
}

/// How far before the oldest pending message the owner's own words are still useful context.
const CONTEXT_BEFORE_MS: i64 = 6 * 3600 * 1000;
/// At most this many owner messages as context per batch (the latest ones).
const CONTEXT_MAX: usize = 20;

/// Every message of `chat` from `since` on (the view the rule judges against).
fn chat_view(conn: &rusqlite::Connection, chat: &str, since: i64) -> rusqlite::Result<Vec<Row>> {
    conn.prepare_cached(&format!(
        "SELECT {MSG_COLS} FROM messages WHERE surface = 'feishu' AND chat_ref = ?1 AND ts >= ?2 ORDER BY ts, id"
    ))?
    .query_map(params![chat, since], read_row)?
    .collect()
}

fn owner_ref(conn: &rusqlite::Connection, cfg: Option<&str>) -> rusqlite::Result<Option<String>> {
    if let Some(o) = cfg {
        return Ok(Some(o.to_owned()));
    }
    conn.prepare_cached("SELECT sender_ref FROM messages WHERE sender_kind = 'owner' LIMIT 1")?
        .query_row([], |r| r.get(0))
        .optional()
}

/// Owner replies close events (§6-1) by [`event_answered`]: an owner message later than the event's last
/// message that answers one of them — live or found by backfill after a reconnect.
pub fn close_answered(tx: &WriteTx<'_>) -> Result<usize, TriageError> {
    let open: Vec<(i64, String)> = tx
        .prepare_cached("SELECT id, msg_ids_json FROM events WHERE state IN ('open', 'seen')")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut views: HashMap<(String, i64), Vec<ChatMsg>> = HashMap::new();
    let mut closed = 0;
    for (id, msg_ids) in open {
        let ids: Vec<i64> = serde_json::from_str(&msg_ids).unwrap_or_default();
        let mut event: Vec<ChatMsg> = Vec::new();
        for mid in ids {
            if let Some(r) = tx
                .prepare_cached(&format!("SELECT {MSG_COLS} FROM messages WHERE id = ?1"))?
                .query_row([mid], read_row)
                .optional()?
            {
                event.push(r.msg);
            }
        }
        let Some(first) = event.iter().min_by_key(|m| m.ts) else {
            continue;
        };
        let key = (first.chat_ref.clone(), first.ts);
        if !views.contains_key(&key) {
            let v = chat_view(tx, &key.0, key.1)?
                .into_iter()
                .map(|r| r.msg)
                .collect();
            views.insert(key.clone(), v);
        }
        let refs: Vec<&ChatMsg> = event.iter().collect();
        if event_answered(&refs, &views[&key]) {
            closed += tx
                .prepare_cached(
                    "UPDATE events SET state = 'done', done_at = ?2, done_by = 'owner@' || source WHERE id = ?1",
                )?
                .execute(params![id, tx.now()])?;
        }
    }
    Ok(closed)
}

/// Up to `limit` pending messages, the owner's messages in the same chats as context (DM replies are
/// stored `skipped` but the model must see them), and the chats' messages for the "answered" rule.
fn load_batch(
    conn: &rusqlite::Connection,
    limit: usize,
    owner: Option<&str>,
) -> rusqlite::Result<(Vec<BatchMessage>, Vec<ChatMsg>)> {
    let pending: Vec<Row> = conn
        .prepare(&format!(
            "SELECT {MSG_COLS} FROM messages WHERE triage_status = 'pending' ORDER BY ts, id LIMIT ?1"
        ))?
        .query_map([limit as i64], read_row)?
        .collect::<rusqlite::Result<_>>()?;
    let mut since: HashMap<String, i64> = HashMap::new();
    for r in &pending {
        let e = since.entry(r.msg.chat_ref.clone()).or_insert(r.msg.ts);
        *e = (*e).min(r.msg.ts);
    }
    let pending_ids: HashSet<i64> = pending.iter().map(|r| r.id).collect();
    let mut view: Vec<ChatMsg> = Vec::new();
    let mut context: Vec<Row> = Vec::new();
    for (chat, t) in &since {
        for r in chat_view(conn, chat, t - CONTEXT_BEFORE_MS)? {
            if r.msg.from_owner && !r.pending && !pending_ids.contains(&r.id) {
                context.push(Row {
                    id: r.id,
                    msg: r.msg.clone(),
                    text: r.text.clone(),
                    pending: false,
                });
            }
            view.push(r.msg);
        }
    }
    context.sort_by_key(|r| std::cmp::Reverse(r.msg.ts));
    context.truncate(CONTEXT_MAX);
    let mut rows: Vec<(Row, bool)> = pending
        .into_iter()
        .map(|r| (r, false))
        .chain(context.into_iter().map(|r| (r, true)))
        .collect();
    rows.sort_by_key(|(r, _)| (r.msg.ts, r.id));
    let batch = rows
        .into_iter()
        .map(|(r, context_only)| {
            let chat = lookup_name(conn, "chat", &r.msg.chat_ref)
                .unwrap_or_else(|| if r.msg.p2p { "私聊" } else { "某群" }.to_owned());
            let sender =
                lookup_name(conn, "person", &r.msg.sender_ref).unwrap_or_else(|| "某人".to_owned());
            let text = replace_internal_ids(&r.text, |id| lookup_any(conn, id), "（某人）");
            let mentions_owner = owner.is_some_and(|o| r.msg.mentions.iter().any(|m| m == o));
            let owner_replied_after = owner_replied(&r.msg, &view);
            BatchMessage {
                row: r.id,
                msg: r.msg,
                chat,
                sender,
                text,
                mentions_owner,
                owner_replied_after,
                context_only,
            }
        })
        .collect();
    Ok((batch, view))
}

impl Triage {
    pub fn new(
        store: Store,
        agent: std::sync::Arc<dyn TriageAgent>,
        roles: RolesHandle,
        cfg: TriageConfig,
    ) -> Self {
        let size = cfg.batch.max(1);
        Self {
            store,
            agent,
            roles,
            cfg,
            failures: Mutex::new(Failures {
                in_a_row: 0,
                next_try: None,
                size,
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Failures> {
        self.failures.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// One pass: close answered events, triage up to `batch` pending messages, close again.
    pub async fn run_once(&self) -> Result<TriageReport, TriageError> {
        let (limit, deferred) = {
            let st = self.state();
            (st.size, st.next_try.is_some_and(|t| Instant::now() < t))
        };
        let mut report = TriageReport {
            events_done: self.store.write(close_answered).await?,
            ..TriageReport::default()
        };
        if deferred {
            report.deferred = true;
            return Ok(report);
        }
        let owner_cfg = self.cfg.owner_ref.clone();
        let (batch, view) = self
            .store
            .read(move |c| {
                let owner = owner_ref(c, owner_cfg.as_deref())?;
                Ok::<_, TriageError>(load_batch(c, limit, owner.as_deref())?)
            })
            .await?;
        let real = batch.iter().filter(|m| !m.context_only).count();
        if real == 0 {
            return Ok(report);
        }
        report.messages = real;
        let answer = if batch.iter().all(|m| m.msg.from_owner || m.context_only) {
            None
        } else {
            let role = self.roles.current().resolve(RoleName::Triage);
            let prompt = build_prompt(&batch, self.cfg.tz_offset_min);
            match self.agent.run(&role, &prompt).await {
                Ok(a) => Some(a),
                Err(e) => return self.failed(e, &batch, report).await,
            }
        };
        let names: Vec<(String, String)> = self
            .store
            .read(|c| {
                let v = c
                    .prepare("SELECT ref, display FROM names")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, TriageError>(v)
            })
            .await?;
        let proposed = match propose(answer.as_deref(), &batch, &view, |id| {
            names.iter().find(|(r, _)| r == id).map(|(_, d)| d.clone())
        }) {
            Ok(p) => p,
            Err(e) => return self.failed(e, &batch, report).await,
        };
        {
            // Grow back gradually: jumping straight to the full size would pull a bad message right back
            // in and restart the search.
            let mut st = self.state();
            st.in_a_row = 0;
            st.next_try = None;
            st.size = (st.size * 2).min(self.cfg.batch.max(1));
        }
        report.events_floor = proposed.iter().filter(|(e, a)| e.floor && !a).count();
        let (open, done, skipped) = self
            .store
            .write(move |tx| write_results(tx, &batch, &proposed))
            .await?;
        report.events_open = open;
        report.events_done += done;
        report.skipped = skipped;
        report.events_done += self.store.write(close_answered).await?;
        info!(?report, "triage pass");
        Ok(report)
    }

    /// The model failed on this batch: back off; after `max_failures` in a row halve the batch, and when a
    /// single message keeps failing alone, log it and skip it so it stops blocking the rest.
    async fn failed(
        &self,
        e: TriageError,
        batch: &[BatchMessage],
        mut report: TriageReport,
    ) -> Result<TriageReport, TriageError> {
        let give_up: Option<i64> = {
            let mut st = self.state();
            st.in_a_row += 1;
            let wait = self
                .cfg
                .backoff
                .saturating_mul(1 << st.in_a_row.saturating_sub(1).min(16))
                .min(self.cfg.max_backoff);
            st.next_try = Some(Instant::now() + wait);
            let real = batch.iter().filter(|m| !m.context_only).count();
            if st.in_a_row < self.cfg.max_failures {
                None
            } else if real > 1 {
                st.size = (real / 2).max(1);
                st.in_a_row = 0;
                warn!(error = %e, size = st.size, "triage keeps failing; halving the batch");
                None
            } else {
                st.in_a_row = 0;
                st.size = self.cfg.batch.max(1);
                batch
                    .iter()
                    .find(|m| !m.context_only && !m.msg.from_owner)
                    .map(|m| m.row)
            }
        };
        let Some(row) = give_up else {
            return Err(e);
        };
        // Alerted, not silent: the message is marked and logged, and everything after it moves on.
        warn!(error = %e, row, "triage gave up on a message the model keeps failing on; skipped");
        report.gave_up = self
            .store
            .write(move |tx| {
                Ok::<_, TriageError>(tx.execute(
                    "UPDATE messages SET triage_status = 'skipped' WHERE id = ?1 AND triage_status = 'pending'",
                    [row],
                )?)
            })
            .await?;
        report.skipped += report.gave_up;
        Ok(report)
    }
}

fn write_results(
    tx: &WriteTx<'_>,
    batch: &[BatchMessage],
    proposed: &[(ProposedEvent, bool)],
) -> Result<(usize, usize, usize), TriageError> {
    let now = tx.now();
    let (mut open, mut done) = (0, 0);
    let mut in_event: HashSet<usize> = HashSet::new();
    for (e, answered) in proposed {
        let first = &batch[e.msgs[0]];
        let rows: Vec<i64> = e.msgs.iter().map(|i| batch[*i].row).collect();
        // Already answered: recorded for the ledger, never shown as something to chase.
        let state = if *answered { "done" } else { "open" };
        let n = tx
            .prepare_cached(
                "INSERT INTO events(source, ref, chat_ref, actor_ref, kind, level, summary, domain, state, done_at,
                                    done_by, msg_ids_json, created_at)
                 VALUES ('feishu', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(source, ref) DO NOTHING",
            )?
            .execute(params![
                first.msg.msg_ref,
                first.msg.chat_ref,
                first.msg.sender_ref,
                e.kind,
                e.level,
                e.summary,
                e.domain,
                state,
                answered.then_some(now),
                answered.then_some("owner@feishu"),
                serde_json::to_string(&rows).map_err(StoreError::from)?,
                now,
            ])?;
        if n == 0 {
            continue;
        }
        let event_id = tx.last_insert_rowid();
        if *answered {
            done += 1;
        } else {
            open += 1;
        }
        for i in &e.msgs {
            in_event.insert(*i);
            tx.prepare_cached(
                "UPDATE messages SET triage_status = 'done', event_id = ?2 WHERE id = ?1",
            )?
            .execute(params![batch[*i].row, event_id])?;
        }
    }
    let mut skipped = 0;
    for (i, m) in batch.iter().enumerate() {
        if !in_event.contains(&i) && !m.context_only {
            skipped += tx
                .prepare_cached(
                    "UPDATE messages SET triage_status = 'skipped' WHERE id = ?1 AND triage_status = 'pending'",
                )?
                .execute([m.row])?;
        }
    }
    Ok((open, done, skipped))
}

/// What the owner reads: open events with their source, and which chats and people were read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Digest {
    pub text: String,
    pub chats_read: Vec<String>,
    pub people_read: Vec<String>,
    pub open_events: usize,
}

/// Digest for messages in `[since_ms, until_ms)` and every event still open. Built only from stored rows.
pub fn digest(
    conn: &rusqlite::Connection,
    since_ms: i64,
    until_ms: i64,
    tz_offset_min: i32,
) -> rusqlite::Result<Digest> {
    let name_or = |kind: &str, id: &str, fallback: &str| {
        lookup_name(conn, kind, id).unwrap_or_else(|| fallback.to_owned())
    };
    let mut chats = BTreeSet::new();
    let mut people = BTreeSet::new();
    {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT chat_ref, sender_ref, sender_kind, json_extract(media_json, '$.chat_type')
             FROM messages WHERE ts >= ?1 AND ts < ?2",
        )?;
        let rows = stmt.query_map(params![since_ms, until_ms], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (chat, sender, kind, chat_type) = row?;
            let fallback = if chat_type.as_deref() == Some("p2p") {
                "私聊"
            } else {
                "未命名群"
            };
            chats.insert(name_or("chat", &chat, fallback));
            if kind != "owner" && kind != "bot" {
                people.insert(name_or("person", &sender, "未解析的人"));
            }
        }
    }
    let mut lines: Vec<(usize, String)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT e.level, e.summary, e.chat_ref, e.actor_ref,
                    (SELECT max(ts) FROM messages WHERE id IN (SELECT value FROM json_each(e.msg_ids_json)))
             FROM events e WHERE e.state IN ('open', 'seen') ORDER BY e.created_at",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })?;
        for row in rows {
            let (level, summary, chat, actor, ts) = row?;
            let rank = LEVELS.iter().position(|l| *l == level).unwrap_or(0);
            let chat = chat.map_or_else(|| "?".to_owned(), |c| name_or("chat", &c, "未命名群"));
            let actor =
                actor.map_or_else(|| "?".to_owned(), |a| name_or("person", &a, "未解析的人"));
            let when = ts.map(|t| clock(t, tz_offset_min)).unwrap_or_default();
            lines.push((rank, format!("- [{chat} · {actor} · {when}] {summary}")));
        }
    }
    lines.sort_by_key(|l| std::cmp::Reverse(l.0));
    let label = |rank: usize| match LEVELS.get(rank).copied() {
        Some("decide") => "要你拍板",
        Some("reply") => "要你回复",
        Some("watch") => "留意",
        _ => "知道一下",
    };
    let mut text = String::new();
    let mut current = None;
    for (rank, line) in &lines {
        if current != Some(*rank) {
            let _ = writeln!(text, "{}：", label(*rank));
            current = Some(*rank);
        }
        let _ = writeln!(text, "{line}");
    }
    if lines.is_empty() {
        text.push_str("没有要追的事。\n");
    }
    let chats_read: Vec<String> = chats.into_iter().collect();
    let people_read: Vec<String> = people.into_iter().collect();
    let _ = write!(
        text,
        "\n这次读了 {} 个会话：{}；涉及的人：{}。",
        chats_read.len(),
        if chats_read.is_empty() {
            "无".to_owned()
        } else {
            chats_read.join("、")
        },
        if people_read.is_empty() {
            "无".to_owned()
        } else {
            people_read.join("、")
        },
    );
    // Last line of defence for §6-2: whatever slipped through is replaced.
    let text = replace_internal_ids(&text, |id| lookup_any(conn, id), "（未解析的对象）");
    if text.contains("（未解析的对象）") {
        warn!("digest had an unresolved internal id");
    }
    Ok(Digest {
        text,
        chats_read,
        people_read,
        open_events: lines.len(),
    })
}
