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
//! What the model leaves out is not trusted blindly either (Q10: a message that needs a reply or a decision
//! is never lost):
//! - a message that @-mentions the owner — including「@所有人」and a reply to one of the owner's messages
//!   without an @ — or a question in a one-to-one chat gets at least a `watch` event unless the owner
//!   already answered it with a non-deferral reply; the model calling such a message `fyi` is raised to
//!   `watch`;
//! - an owner reply closes a `reply` / `decide` event only when the model says it is settled: in the same
//!   batch, if the model still raises `reply` / `decide` after seeing the owner's reply, it stays `open`
//!   (respect the model); for an event raised earlier, it goes into the next batch's「已有事项」section and
//!   closes only when listed in `settled` (with the deferral keyword list as a keep-open fallback).
//! - The agent being unreachable (or timing out, or no node) only backs off: it never counts against a
//!   message. A batch whose *output* keeps breaking is halved until one message breaks it alone; such
//!   messages are collected into `suspects`, excluded from `load_batch`, and given up on (each as a `watch`
//!   event quoting it) only after another batch that actually calls the model succeeds. When no provable
//!   batch exists, exponential backoff is preserved.

pub mod eval;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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
use crate::feishu::message::MENTION_ALL;
use crate::feishu::openapi::BoxFut;
use crate::store::{Store, StoreError, WriteTx};

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum TriageError {
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The agent could not be reached, timed out, had no node, or failed; messages stay pending for the
    /// next pass and nothing is counted against them (only the backoff grows).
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
    /// Message text (used by [`owner_replied`] / [`event_answered`] to ignore deferrals).
    pub text: String,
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

/// The owner answered `x` in `chat` with a non-deferral reply (N6: used live, by the floor, by the
/// prompt annotation, and by offline evaluation).
pub fn owner_replied(x: &ChatMsg, chat: &[ChatMsg]) -> bool {
    chat.iter()
        .any(|o| answered_by(o, x, chat) && !looks_deferral(Some(&o.text)))
}

/// An event is answered only by a non-deferral owner message later than its last message that
/// answers one of them.
pub fn event_answered(event: &[&ChatMsg], chat: &[ChatMsg]) -> bool {
    let Some(last) = event.iter().map(|m| m.ts).max() else {
        return false;
    };
    chat.iter()
        .filter(|o| o.from_owner && o.ts > last && !looks_deferral(Some(&o.text)))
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
    build_prompt_with(batch, &[], tz_offset_min)
}

/// [`build_prompt`] plus earlier events the owner has answered since, for the model to judge.
pub fn build_prompt_with(batch: &[BatchMessage], reviews: &[Review], tz_offset_min: i32) -> String {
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
         \"level\":\"fyi|watch|reply|decide\",\"summary\":\"…\",\"domain\":\"work|personal\"}],\
         \"settled\":[\"E编号\"…]}\n",
    );
    if !reviews.is_empty() {
        p.push_str(
            "\n已有事项（之前立的、本人后来回过）：只把确实已经了结的放进 settled；本人只是说「收到」「稍后」\
             「明天看」这类、还欠着答复或决定的，不算了结。\n",
        );
        for (i, r) in reviews.iter().enumerate() {
            let _ = writeln!(
                p,
                "[E{i}] {} / {}：{}｜本人回复：{}",
                r.chat,
                r.asker,
                r.summary.replace('\n', " "),
                r.reply_text.replace('\n', " ")
            );
        }
    }
    p.push_str("\n消息：\n");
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

/// Owner words that put a matter off rather than settle it (fallback only: the model judges first).
const DEFERRALS: &[&str] = &[
    "收到",
    "稍后",
    "晚点",
    "回头",
    "明天",
    "下周",
    "等我",
    "我看看",
    "看一下",
    "看下",
    "再说",
    "再看",
    "改天",
    "有空",
    "待会",
    "一会",
];

/// Reads as a deferral: short, and made of a deferral phrase. Unknown text (`None`) counts as one, so a
/// reply the code cannot see keeps the event open.
pub fn looks_deferral(text: Option<&str>) -> bool {
    let Some(t) = text else {
        return true;
    };
    let t = t.trim().to_lowercase();
    t.chars().count() <= 20 && DEFERRALS.iter().any(|d| t.contains(d))
}

const NEEDS_ANSWER: &[&str] = &["reply", "decide"];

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
    // Something addressed to the owner is at least worth a look, whatever the model thought.
    for e in &mut events {
        if e.level == "fyi" && e.msgs.iter().any(|i| batch[*i].mentions_owner) {
            e.level = "watch".into();
        }
    }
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
            // N5: when the model still raises `reply` / `decide` after seeing the owner's reply in
            // this batch, respect the model and keep it `open`. `looks_deferral` is only a fallback
            // against closing, never a way to hard-close what the model raised.
            let answered = if NEEDS_ANSWER.contains(&e.level.as_str()) {
                false
            } else {
                let msgs: Vec<&ChatMsg> = e.msgs.iter().map(|i| &batch[*i].msg).collect();
                event_answered(&msgs, chat)
            };
            (e, answered)
        })
        .collect())
}

/// The latest owner message that answers the event ([`event_answered`]'s witness).
pub fn answering<'a>(event: &[&ChatMsg], chat: &'a [ChatMsg]) -> Option<&'a ChatMsg> {
    let last = event.iter().map(|m| m.ts).max()?;
    chat.iter()
        .filter(|o| o.from_owner && o.ts > last)
        .filter(|o| event.iter().any(|x| answered_by(o, x, chat)))
        .max_by_key(|o| o.ts)
}

/// The watch event raised for a message given up on: its own words (ids already masked), never a skip.
pub fn give_up_event(i: usize, m: &BatchMessage) -> ProposedEvent {
    ProposedEvent {
        msgs: vec![i],
        kind: "ask".into(),
        level: "watch".into(),
        summary: said(m),
        domain: "work".into(),
        floor: true,
    }
}

/// An earlier `reply` / `decide` event the owner has since answered: shown to the model to judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub event_id: i64,
    pub chat: String,
    pub asker: String,
    pub summary: String,
    pub reply_ref: String,
    /// Ids masked.
    pub reply_text: String,
}

/// Which「已有事项」the model says are settled (`"settled": ["E0", …]`, numbers accepted).
pub fn parse_settled(answer: &str, n: usize) -> Vec<usize> {
    let Some(v) = json_object(answer).and_then(|j| serde_json::from_str::<Value>(j).ok()) else {
        return vec![];
    };
    let mut out: Vec<usize> = v
        .get("settled")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|x| {
            x.as_u64().or_else(|| {
                x.as_str()
                    .map(|s| s.trim().trim_start_matches(['E', 'e']))
                    .and_then(|s| s.parse().ok())
            })
        })
        .filter_map(|i| usize::try_from(i).ok())
        .filter(|i| *i < n)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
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
    /// One model call longer than this counts as the agent being unavailable ※.
    pub agent_timeout: Duration,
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
            agent_timeout: Duration::from_secs(180),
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
    /// Messages given up on (each raised as a `watch` event) after the model kept failing on them alone
    /// while another batch succeeded.
    pub gave_up: usize,
    /// Earlier reply / decide events shown to the model because the owner answered them since.
    pub reviewed: usize,
}

/// Retry state across passes.
#[derive(Debug)]
struct Failures {
    /// Failures in a row of any kind: sets the backoff.
    in_a_row: u32,
    /// Unreadable outputs in a row on the current batch: decides halving. The agent being unavailable
    /// never counts here.
    bad_output: u32,
    next_try: Option<Instant>,
    /// Current batch size: halved while a batch keeps failing, doubled back up on each success.
    size: usize,
    /// Messages that broke the model alone, set aside until another batch that actually calls the
    /// model succeeds (N3/N4).
    suspects: BTreeMap<i64, BatchMessage>,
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
    let text: String = r.get(11)?;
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
            text: text.clone(),
        },
        text,
        pending: status == "pending",
    })
}

/// `parent` is one of the owner's messages.
fn replies_to_owner(conn: &rusqlite::Connection, parent: &str) -> bool {
    conn.prepare_cached(
        "SELECT 1 FROM messages WHERE surface = 'feishu' AND msg_ref = ?1 AND sender_kind = 'owner'",
    )
    .and_then(|mut s| s.exists([parent]))
    .unwrap_or(false)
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
///
/// `reply` / `decide` events are not closed here: the model judges the owner's reply first ([`Review`]).
pub fn close_answered(tx: &WriteTx<'_>) -> Result<usize, TriageError> {
    let open: Vec<(i64, String)> = tx
        .prepare_cached(
            "SELECT id, msg_ids_json FROM events
             WHERE state IN ('open', 'seen') AND level NOT IN ('reply', 'decide')",
        )?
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

/// `(id, msg_ids_json, summary, chat_ref, actor_ref, reviewed_ref)` of an open reply / decide event.
type OpenReplyEvent = (
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// Open `reply` / `decide` events with an owner reply the model has not judged yet.
fn load_reviews(conn: &rusqlite::Connection) -> Result<Vec<Review>, TriageError> {
    let open: Vec<OpenReplyEvent> = conn
        .prepare_cached(
            "SELECT id, msg_ids_json, summary, chat_ref, actor_ref, reviewed_ref FROM events
             WHERE state IN ('open', 'seen') AND level IN ('reply', 'decide') ORDER BY id",
        )?
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for (id, msg_ids, summary, chat, actor, reviewed) in open {
        let ids: Vec<i64> = serde_json::from_str(&msg_ids).unwrap_or_default();
        let mut event: Vec<ChatMsg> = Vec::new();
        for mid in ids {
            if let Some(r) = conn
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
        let rows = chat_view(conn, &first.chat_ref, first.ts)?;
        let view: Vec<ChatMsg> = rows.iter().map(|r| r.msg.clone()).collect();
        let refs: Vec<&ChatMsg> = event.iter().collect();
        let Some(o) = answering(&refs, &view) else {
            continue;
        };
        if reviewed.as_deref() == Some(o.msg_ref.as_str()) {
            continue;
        }
        let text = rows
            .iter()
            .find(|r| r.msg.msg_ref == o.msg_ref)
            .map(|r| r.text.clone())
            .unwrap_or_default();
        out.push(Review {
            event_id: id,
            chat: chat
                .and_then(|c| lookup_name(conn, "chat", &c))
                .unwrap_or_else(|| "某会话".to_owned()),
            asker: actor
                .and_then(|a| lookup_name(conn, "person", &a))
                .unwrap_or_else(|| "某人".to_owned()),
            summary,
            reply_ref: o.msg_ref.clone(),
            reply_text: replace_internal_ids(&text, |id| lookup_any(conn, id), "（某人）"),
        });
    }
    Ok(out)
}

/// The model's verdict on the reviews: settled (and not a deferral by the fallback list) → done; anything
/// else stays open and remembers the reply it was judged on.
fn apply_reviews(
    tx: &WriteTx<'_>,
    reviews: &[Review],
    settled: &[usize],
) -> Result<usize, TriageError> {
    let mut closed = 0;
    for (i, r) in reviews.iter().enumerate() {
        if settled.contains(&i) && !looks_deferral(Some(&r.reply_text)) {
            closed += tx
                .prepare_cached(
                    "UPDATE events SET state = 'done', done_at = ?2, done_by = 'owner@feishu'
                     WHERE id = ?1 AND state IN ('open', 'seen')",
                )?
                .execute(params![r.event_id, tx.now()])?;
        } else {
            tx.prepare_cached("UPDATE events SET reviewed_ref = ?2 WHERE id = ?1")?
                .execute(params![r.event_id, r.reply_ref])?;
        }
    }
    Ok(closed)
}

/// Whether there is any work excluding `exclude` that would actually invoke the model (a non-owner
/// pending message or a pending review).
fn has_provable_work(conn: &rusqlite::Connection, exclude: &[i64]) -> Result<bool, TriageError> {
    let excluded_json = serde_json::to_string(exclude).unwrap_or_else(|_| "[]".to_owned());
    let has_msg: bool = conn
        .prepare_cached(
            "SELECT 1 FROM messages
             WHERE triage_status = 'pending'
               AND sender_kind != 'owner'
               AND id NOT IN (SELECT value FROM json_each(?1))
             LIMIT 1",
        )?
        .exists([excluded_json])?;
    if has_msg {
        return Ok(true);
    }
    Ok(!load_reviews(conn)?.is_empty())
}

/// Up to `limit` pending messages (excluding every id in `exclude`), the owner's messages in the
/// same chats as context (DM replies are stored `skipped` but the model must see them), and the
/// chats' messages for the "answered" rule.
fn load_batch(
    conn: &rusqlite::Connection,
    limit: usize,
    owner: Option<&str>,
    exclude: &[i64],
) -> rusqlite::Result<(Vec<BatchMessage>, Vec<ChatMsg>)> {
    let excluded_json = serde_json::to_string(exclude).unwrap_or_else(|_| "[]".to_owned());
    let pending: Vec<Row> = conn
        .prepare(&format!(
            "SELECT {MSG_COLS} FROM messages
             WHERE triage_status = 'pending'
               AND id NOT IN (SELECT value FROM json_each(?2))
             ORDER BY ts, id LIMIT ?1"
        ))?
        .query_map(params![limit as i64, excluded_json], read_row)?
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
            // @ the owner, @所有人, or a reply to one of the owner's messages (a follow-up needs no @).
            let mentions_owner = r
                .msg
                .mentions
                .iter()
                .any(|m| m == MENTION_ALL || owner.is_some_and(|o| m == o))
                || r.msg
                    .parent_ref
                    .as_deref()
                    .is_some_and(|p| replies_to_owner(conn, p));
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
                bad_output: 0,
                next_try: None,
                size,
                suspects: BTreeMap::new(),
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Failures> {
        self.failures.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// One pass: close answered events, triage up to `batch` pending messages (and let the model judge
    /// earlier reply / decide events the owner has answered since), close again.
    pub async fn run_once(&self) -> Result<TriageReport, TriageError> {
        let (limit, deferred, suspect_ids) = {
            let st = self.state();
            (
                st.size,
                st.next_try.is_some_and(|t| Instant::now() < t),
                st.suspects.keys().copied().collect::<Vec<i64>>(),
            )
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
        let excluded = suspect_ids.clone();
        let (mut batch, mut view, reviews) = self
            .store
            .read(move |c| {
                let owner = owner_ref(c, owner_cfg.as_deref())?;
                let (b, v) = load_batch(c, limit, owner.as_deref(), &excluded)?;
                Ok::<_, TriageError>((b, v, load_reviews(c)?))
            })
            .await?;
        // Nothing else pending at all (and no reviews to prove the model on): try one suspect alone
        // again (backoff only, never given up without a real model call succeeding on another batch).
        let mut proving = !suspect_ids.is_empty();
        if proving && reviews.is_empty() && batch.iter().all(|m| m.context_only) {
            let owner_cfg = self.cfg.owner_ref.clone();
            (batch, view) = self
                .store
                .read(move |c| {
                    let owner = owner_ref(c, owner_cfg.as_deref())?;
                    Ok::<_, TriageError>(load_batch(c, 1, owner.as_deref(), &[])?)
                })
                .await?;
            proving = false;
        }
        let real = batch.iter().filter(|m| !m.context_only).count();
        if real == 0 && reviews.is_empty() {
            return Ok(report);
        }
        report.messages = real;
        report.reviewed = reviews.len();
        let needs_model =
            !reviews.is_empty() || batch.iter().any(|m| !m.msg.from_owner && !m.context_only);
        let answer = if needs_model {
            let role = self.roles.current().resolve(RoleName::Triage);
            let prompt = build_prompt_with(&batch, &reviews, self.cfg.tz_offset_min);
            let call = tokio::time::timeout(self.cfg.agent_timeout, self.agent.run(&role, &prompt));
            match call.await {
                Ok(Ok(a)) => Some(a),
                Ok(Err(e)) => return Err(self.failed(e, &batch).await),
                Err(_) => {
                    let e = TriageError::Agent("timed out".into());
                    return Err(self.failed(e, &batch).await);
                }
            }
        } else {
            None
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
            Err(e) => return Err(self.failed(e, &batch).await),
        };
        let settled = answer
            .as_deref()
            .map(|a| parse_settled(a, reviews.len()))
            .unwrap_or_default();
        // N3/N4: only a pass that actually called the model and passed validation proves the model
        // works; if suspects were excluded for this pass, give up on all of them as `watch` events.
        let give_up: Vec<BatchMessage> = if needs_model {
            // Grow back gradually: jumping straight to the full size would pull a bad message right back
            // in and restart the search.
            let mut st = self.state();
            st.in_a_row = 0;
            st.bad_output = 0;
            st.next_try = None;
            st.size = (st.size * 2).min(self.cfg.batch.max(1));
            if proving {
                std::mem::take(&mut st.suspects).into_values().collect()
            } else {
                // A fallback retry on a suspect succeeded: release the rest to be retried normally.
                st.suspects.clear();
                vec![]
            }
        } else {
            vec![]
        };
        report.events_floor = proposed.iter().filter(|(e, a)| e.floor && !a).count();
        let (open, done, skipped) = self
            .store
            .write(move |tx| write_results(tx, &batch, &view, &proposed))
            .await?;
        report.events_open = open;
        report.events_done += done;
        report.skipped = skipped;
        if !reviews.is_empty() {
            report.events_done += self
                .store
                .write(move |tx| apply_reviews(tx, &reviews, &settled))
                .await?;
        }
        if !give_up.is_empty() {
            for m in &give_up {
                warn!(
                    row = m.row,
                    "triage gave up on a message the model keeps failing on; raised as watch"
                );
            }
            let events: Vec<(ProposedEvent, bool)> = give_up
                .iter()
                .enumerate()
                .map(|(i, m)| (give_up_event(i, m), false))
                .collect();
            let count = give_up.len();
            let (opened, _, _) = self
                .store
                .write(move |tx| write_results(tx, &give_up, &[], &events))
                .await?;
            report.gave_up = count;
            report.events_open += opened;
            report.events_floor += opened;
        }
        report.events_done += self.store.write(close_answered).await?;
        info!(?report, "triage pass");
        Ok(report)
    }

    /// The model failed on this batch: always back off. An unavailable agent stops there. An unreadable
    /// answer counts against the batch: after `max_failures` in a row the batch is halved, and a message
    /// that keeps failing alone is added to `suspects` (given up on only once another batch that calls
    /// the model works). Exponential backoff is cleared only when a provable batch actually remains.
    async fn failed(&self, e: TriageError, batch: &[BatchMessage]) -> TriageError {
        let mut isolated: Option<Vec<i64>> = None;
        {
            let mut st = self.state();
            st.in_a_row += 1;
            let wait = self
                .cfg
                .backoff
                .saturating_mul(1 << st.in_a_row.saturating_sub(1).min(16))
                .min(self.cfg.max_backoff);
            st.next_try = Some(Instant::now() + wait);
            if matches!(e, TriageError::Agent(_)) {
                warn!(error = %e, "triage agent unavailable; backing off, nothing counted against the messages");
                return e;
            }
            st.bad_output += 1;
            let real: Vec<&BatchMessage> = batch
                .iter()
                .filter(|m| !m.context_only && !m.msg.from_owner)
                .collect();
            if st.bad_output < self.cfg.max_failures {
                return e;
            }
            st.bad_output = 0;
            if real.len() > 1 {
                st.size = (real.len() / 2).max(1);
                warn!(error = %e, size = st.size, "triage output keeps breaking; halving the batch");
            } else if let Some(m) = real.first() {
                // Set aside into the suspect set, not skipped: the next pass runs the rest without
                // any suspect in the set.
                let newly_isolated = st.suspects.insert(m.row, (*m).clone()).is_none();
                warn!(
                    error = %e,
                    row = m.row,
                    suspects = st.suspects.len(),
                    "triage output breaks on one message; setting it aside"
                );
                st.size = self.cfg.batch.max(1);
                if newly_isolated {
                    isolated = Some(st.suspects.keys().copied().collect());
                }
            }
        }
        if let Some(excluded) = isolated {
            let has_provable = self
                .store
                .read(move |c| has_provable_work(c, &excluded))
                .await
                .unwrap_or(false);
            if has_provable {
                let mut st = self.state();
                st.next_try = None;
            }
        }
        e
    }
}

fn write_results(
    tx: &WriteTx<'_>,
    batch: &[BatchMessage],
    view: &[ChatMsg],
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
        // If the model kept a reply / decide event open after already seeing the latest owner reply
        // in this batch, remember that reply so the next pass does not re-ask about the same text.
        let reviewed_ref: Option<&str> = if !*answered && NEEDS_ANSWER.contains(&e.level.as_str()) {
            let msgs: Vec<&ChatMsg> = e.msgs.iter().map(|i| &batch[*i].msg).collect();
            answering(&msgs, view)
                .filter(|o| batch.iter().any(|b| b.msg.msg_ref == o.msg_ref))
                .map(|o| o.msg_ref.as_str())
        } else {
            None
        };
        let n = tx
            .prepare_cached(
                "INSERT INTO events(source, ref, chat_ref, actor_ref, kind, level, summary, domain, state, done_at,
                                    done_by, msg_ids_json, reviewed_ref, created_at)
                 VALUES ('feishu', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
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
                reviewed_ref,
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
