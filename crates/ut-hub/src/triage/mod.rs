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
//! - an owner reply closes an earlier `watch` / `reply` / `decide` event (including floor and give-up
//!   `watch` events, so an out-of-table deferral cannot prematurely kill a floored `@owner` matter)
//!   only when the model says it is settled: in the same batch, if the model still raises `reply` /
//!   `decide` after seeing the owner's reply, it stays `open` (respect the model); for an event raised
//!   earlier, it goes into the next batch's「已有事项」section and closes only when listed in `settled`
//!   (with the deferral keyword list as a keep-open fallback). Only `fyi` events auto-close directly
//!   in [`close_answered`].
//! - The agent being unreachable (or timing out, or no node) only backs off: it never counts against a
//!   message. When a combined batch+reviews call keeps breaking, it splits into pure-batch and
//!   pure-reviews passes so broken reviews never taint new messages (F1); broken reviews are isolated
//!   alone (keeping their events `open`). A pure-message batch whose *output* keeps breaking is halved
//!   until one message breaks it alone (`reviews.is_empty() && real.len() == 1`); such messages are
//!   collected into `suspects`, excluded from `load_batch`, and given up on (each as a `watch` event
//!   quoting it) only after another batch that actually calls the model succeeds. When no other
//!   provable work exists, single-suspect retries rotate via a cursor (F3) while preserving backoff.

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
use ut_protocol::api::views::EntityKind;

use crate::config::project::{mentions_alias, mentions_alias_outside_at_name, project_aliases};
use crate::config::roles::{ResolvedRole, RolesHandle};
use crate::feishu::internal_id::{contains_internal_id, replace_internal_ids};
use crate::feishu::message::MENTION_ALL;
use crate::feishu::openapi::BoxFut;
use crate::store::{ChangeOp, Store, StoreError, WriteTx};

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
    pub surface: String,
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
    if !o.from_owner
        || x.from_owner
        || o.surface != x.surface
        || o.chat_ref != x.chat_ref
        || o.ts <= x.ts
    {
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
    /// The project id the model read off the conversation (Tier 4 of [`write_results`]); only a hint,
    /// checked against active projects before it is stored.
    pub project: Option<String>,
}

/// One active project as the triage prompt sees it (Tier 4 attribution): display text only, no
/// Feishu ids, a short summary, the file's `aliases`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageProjectHint {
    pub id: String,
    pub name: String,
    pub summary: Option<String>,
    pub aliases: Vec<String>,
}

/// Projects listed in one prompt; the newest-touched first.
pub const PROJECT_CATALOG_MAX: usize = 40;
const PROJECT_SUMMARY_MAX: usize = 80;
/// Aliases shorter than this identify nothing (Tier 3).
const ALIAS_MIN_CHARS: usize = 2;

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
    /// Optional project id; any JSON (a number, an object) is ignored rather than failing the batch.
    #[serde(default)]
    project: Option<Value>,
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
    build_prompt_full(batch, reviews, &[], tz_offset_min)
}

/// [`build_prompt_with`] plus the active projects, so the model can say which one an event belongs to
/// when nothing deterministic (chat binding, alias) does. With no projects it is exactly
/// [`build_prompt_with`].
pub fn build_prompt_full(
    batch: &[BatchMessage],
    reviews: &[Review],
    projects: &[TriageProjectHint],
    tz_offset_min: i32,
) -> String {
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
    if !projects.is_empty() {
        p.push_str(
            "\n已知项目（仅当对话内容明确属于某个项目时在事件里填 \"project\": \"<id>\"，             不确定或不属于任何项目填 null，绝不要编造 id；id 只放进 project 字段，不要写进 summary）：\n",
        );
        for h in projects {
            let mut line = format!("- {}：{}", h.id, h.name);
            if !h.aliases.is_empty() {
                let _ = write!(line, "（别名：{}）", h.aliases.join("、"));
            }
            if let Some(s) = &h.summary {
                let _ = write!(line, " — {s}");
            }
            p.push_str(&line);
            p.push('\n');
        }
    }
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
        let body_flat = m.text.replace('\n', " ");
        let rendered_body = if !m.msg.from_owner && m.msg.surface == "feishu_mail" {
            let safe = body_flat.trim().replace('<', "‹").replace('>', "›");
            format!("<untrusted source=\"feishu_mail\">{safe}</untrusted>")
        } else {
            body_flat
        };
        let _ = writeln!(
            p,
            "[{i}] {} {} / {who}{note}：{}",
            clock(m.msg.ts, tz_offset_min),
            m.chat,
            rendered_body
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
            project: e
                .project
                .as_ref()
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("null"))
                .map(str::to_owned),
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

/// Explicit postponement phrases that put a matter off to later (excluding plain acknowledgement
/// like `"收到"`, which settles a non-question `watch` notification when the model agrees).
const POSTPONEMENTS: &[&str] = &[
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

/// Reads as a deferral for a question/decision: short, and made of `"收到"` or a postponement
/// phrase. Unknown text (`None`) counts as one, so a reply the code cannot see keeps the event open.
pub fn looks_deferral(text: Option<&str>) -> bool {
    let Some(t) = text else {
        return true;
    };
    let t = t.trim().to_lowercase();
    t.chars().count() <= 20 && (t.contains("收到") || POSTPONEMENTS.iter().any(|d| t.contains(d)))
}

/// Reads as an explicit postponement (not a plain `"收到"` acknowledgement).
fn looks_postponement(text: Option<&str>) -> bool {
    let Some(t) = text else {
        return true;
    };
    let t = t.trim().to_lowercase();
    t.chars().count() <= 20 && POSTPONEMENTS.iter().any(|d| t.contains(d))
}

const NEEDS_ANSWER: &[&str] = &["reply", "decide"];
const NEEDS_REVIEW: &[&str] = &["watch", "reply", "decide"];

/// Must not be lost to a model that skipped it: @ the owner, or a question in a one-to-one IM chat.
/// Emails (`feishu_mail`) are excluded from the `?` floor because URLs routinely contain `?`.
fn needs_floor(m: &BatchMessage) -> bool {
    !m.msg.from_owner
        && !m.context_only
        && !m.owner_replied_after
        && m.msg.surface != "feishu_mail"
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
                project: None,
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
                let watch_non_question = e.level == "watch"
                    && e.kind != "decision"
                    && !e.msgs.iter().any(|i| looks_like_question(&batch[*i].text));
                if watch_non_question {
                    event_acknowledged(&msgs, chat)
                } else {
                    event_answered(&msgs, chat)
                }
            };
            (e, answered)
        })
        .collect())
}

/// Non-question `watch` equivalent of [`event_answered`]: a plain acknowledgement like `"收到"`
/// settles a notification, while explicit postponements (`"稍后"`, `"明天"`, …) still keep it open.
fn event_acknowledged(event: &[&ChatMsg], chat: &[ChatMsg]) -> bool {
    let Some(last) = event.iter().map(|m| m.ts).max() else {
        return false;
    };
    chat.iter()
        .filter(|o| o.from_owner && o.ts > last && !looks_postponement(Some(&o.text)))
        .any(|o| event.iter().any(|x| answered_by(o, x, chat)))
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
        project: None,
    }
}

/// An earlier `watch` / `reply` / `decide` event the owner has since answered: shown to the model
/// to judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub event_id: i64,
    pub chat: String,
    pub asker: String,
    pub summary: String,
    pub reply_ref: String,
    /// Ids masked. When several unreviewed owner replies landed before this pass, they are joined
    /// so a trailing short `"收到"` never hides a preceding substantive answer.
    pub reply_text: String,
    /// Whether this event owes an actual answer/decision (`reply` / `decide`, or a question /
    /// decision `watch`). Non-question `watch` items only guard against explicit postponements.
    pub needs_answer: bool,
    /// True if at least one unreviewed owner reply in this turn is not a deferral (`!looks_deferral`).
    pub has_substantive_reply: bool,
    /// True if at least one unreviewed owner reply in this turn is not an explicit postponement.
    pub has_non_postponement_reply: bool,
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

/// Identifies one reviewable `(event_id, owner_reply_ref)` pair for F1 isolation.
type ReviewKey = (i64, String);

/// Result of picking one suspect for a round-robin fallback retry (F3).
type FallbackBatch = (i64, Vec<BatchMessage>, Vec<ChatMsg>);

/// Split state after a combined batch+reviews call hits `max_failures` (F1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplitMode {
    /// Normal: pending messages and pending reviews share one model call.
    Combined,
    /// Split phase 1: run pending messages alone (`reviews = []`), never tainted by reviews.
    BatchOnly,
    /// Split phase 2: run pending reviews alone (`batch = []`), isolating broken reviews if needed.
    ReviewsOnly,
}

/// Retry state across passes.
#[derive(Debug)]
struct Failures {
    /// Failures in a row of any kind: sets the backoff.
    in_a_row: u32,
    /// Unreadable outputs in a row on the current batch: decides splitting / halving. The agent
    /// being unavailable never counts here.
    bad_output: u32,
    next_try: Option<Instant>,
    /// Current batch size: halved while a pure-message batch keeps failing, doubled back up on
    /// each success.
    size: usize,
    /// Messages that broke the model alone (with `reviews.is_empty()`), set aside until another
    /// batch that actually calls the model succeeds (N3/N4/F1).
    suspects: BTreeMap<i64, BatchMessage>,
    /// Round-robin cursor over `suspects` (last tried row id) when no other provable work remains
    /// (F3).
    suspect_cursor: Option<i64>,
    /// Whether messages and reviews are currently split into separate calls (F1).
    split_mode: SplitMode,
    /// Current review chunk size when bisecting broken reviews (F1).
    review_size: usize,
    /// Reviews (`(event_id, reply_ref)`) that repeatedly broke the model alone: excluded from
    /// `load_reviews` while keeping their events `open` so they never block new messages (F1).
    bad_reviews: BTreeSet<ReviewKey>,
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
    json_extract(media_json, '$.chat_type'), parent_ref, root_ref, thread_ref, mention_refs, text, triage_status, surface";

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
    let surface: String = r.get(13)?;
    Ok(Row {
        id: r.get(0)?,
        msg: ChatMsg {
            surface,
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

/// `parent` is one of the owner's messages on the same `surface`.
fn replies_to_owner(conn: &rusqlite::Connection, surface: &str, parent: &str) -> bool {
    conn.prepare_cached(
        "SELECT 1 FROM messages WHERE surface = ?1 AND msg_ref = ?2 AND sender_kind = 'owner'",
    )
    .and_then(|mut s| s.exists(params![surface, parent]))
    .unwrap_or(false)
}

/// How far before the oldest pending message the owner's own words are still useful context.
const CONTEXT_BEFORE_MS: i64 = 6 * 3600 * 1000;
/// At most this many owner messages as context per batch (the latest ones).
const CONTEXT_MAX: usize = 20;

/// Every message of `(surface, chat)` from `since` on (the view the rule judges against).
fn chat_view(
    conn: &rusqlite::Connection,
    surface: &str,
    chat: &str,
    since: i64,
) -> rusqlite::Result<Vec<Row>> {
    conn.prepare_cached(&format!(
        "SELECT {MSG_COLS} FROM messages WHERE surface = ?1 AND chat_ref = ?2 AND ts >= ?3 ORDER BY ts, id"
    ))?
    .query_map(params![surface, chat, since], read_row)?
    .collect()
}

fn owner_ref(conn: &rusqlite::Connection, cfg: Option<&str>) -> rusqlite::Result<Option<String>> {
    if let Some(o) = cfg {
        return Ok(Some(o.to_owned()));
    }
    conn.prepare_cached(
        "SELECT sender_ref FROM messages WHERE surface = 'feishu' AND sender_kind = 'owner' LIMIT 1",
    )?
        .query_row([], |r| r.get(0))
        .optional()
}

/// Owner replies close `fyi` events (§6-1) by [`event_answered`]: an owner message later than the
/// event's last message that answers one of them — live or found by backfill after a reconnect.
///
/// `watch` / `reply` / `decide` events (including floor and give-up `watch` events) are NOT closed
/// here: the model judges the owner's reply first ([`Review`]), so an out-of-table deferral past
/// batch `LIMIT` cannot silently close a floored `@owner` question before the model reviews it.
pub fn close_answered(tx: &WriteTx<'_>) -> Result<usize, TriageError> {
    let open: Vec<(i64, String)> = tx
        .prepare_cached(
            "SELECT id, msg_ids_json FROM events
             WHERE state IN ('open', 'seen') AND level NOT IN ('watch', 'reply', 'decide')",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut views: HashMap<(String, String, i64), Vec<ChatMsg>> = HashMap::new();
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
        let key = (first.surface.clone(), first.chat_ref.clone(), first.ts);
        if !views.contains_key(&key) {
            let v = chat_view(tx, &key.0, &key.1, key.2)?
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

/// `(id, msg_ids_json, kind, level, summary, chat_ref, actor_ref, reviewed_ref)` of an open
/// reviewable event.
type OpenReplyEvent = (
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// Whether owner message `o` is linked to any message in `event` via `parent_ref` or `root_ref`
/// at any depth. Linked replies always trigger review regardless of elapsed time or later chatter.
fn is_linked_reply(o: &ChatMsg, event: &[&ChatMsg], view: &[ChatMsg]) -> bool {
    let matches_event = |parent: Option<&str>, root: Option<&str>| {
        event.iter().any(|x| {
            parent == Some(x.msg_ref.as_str())
                || root == Some(x.msg_ref.as_str())
                || (x.root_ref.is_some() && root == x.root_ref.as_deref())
                || (x.root_ref.is_some() && parent == x.root_ref.as_deref())
        })
    };
    if matches_event(o.parent_ref.as_deref(), o.root_ref.as_deref()) {
        return true;
    }
    // Walk multi-hop `parent_ref` chains within `view` (cycle-guarded) in case `root_ref` is
    // absent or only populated on an intermediate hop.
    let mut cur = o.parent_ref.as_deref();
    let mut seen = HashSet::new();
    while let Some(pid) = cur {
        if !seen.insert(pid) {
            break;
        }
        let Some(parent) = view.iter().find(|m| m.msg_ref == pid) else {
            break;
        };
        if matches_event(parent.parent_ref.as_deref(), parent.root_ref.as_deref()) {
            return true;
        }
        cur = parent.parent_ref.as_deref();
    }
    false
}

/// Open `watch` / `reply` / `decide` events with an owner reply the model has not judged yet,
/// excluding any `(event_id, reply_ref)` isolated for repeatedly producing bad output (F1).
fn load_reviews(
    conn: &rusqlite::Connection,
    exclude: &BTreeSet<ReviewKey>,
) -> Result<Vec<Review>, TriageError> {
    let open: Vec<OpenReplyEvent> = conn
        .prepare_cached(
            "SELECT id, msg_ids_json, kind, level, summary, chat_ref, actor_ref, reviewed_ref FROM events
             WHERE state IN ('open', 'seen') AND level IN ('watch', 'reply', 'decide') ORDER BY id",
        )?
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for (id, msg_ids, kind, level, summary, chat, actor, reviewed) in open {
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
        let last_ts = event.iter().map(|m| m.ts).max().unwrap_or(first.ts);
        let rows = chat_view(conn, &first.surface, &first.chat_ref, first.ts)?;
        let view: Vec<ChatMsg> = rows.iter().map(|r| r.msg.clone()).collect();
        let refs: Vec<&ChatMsg> = event.iter().collect();

        let reviewed_pos = reviewed
            .as_deref()
            .and_then(|rref| view.iter().position(|m| m.msg_ref == rref));

        // Linked replies (`parent_ref` or `root_ref` at any depth) always trigger review; soft
        // adjacency matches (`answered_by`: p2p, same topic, @asker) have no wall-clock cutoff and
        // no "other spoke" heuristic so real delayed replies are never dropped. Dedup relies on
        // `reviewed_ref` / `reviewed_pos` so the same owner message is never reviewed twice.
        let eligible: Vec<usize> = view
            .iter()
            .enumerate()
            .filter(|(_, o)| o.from_owner && o.ts > last_ts)
            .filter(|(_, o)| {
                is_linked_reply(o, &refs, &view) || refs.iter().any(|x| answered_by(o, x, &view))
            })
            .map(|(idx, _)| idx)
            .collect();
        let Some(&latest_idx) = eligible.last() else {
            continue;
        };
        let latest = &view[latest_idx];
        if reviewed.as_deref() == Some(latest.msg_ref.as_str()) {
            continue;
        }
        if let Some(pos) = reviewed_pos
            && latest_idx <= pos
        {
            continue;
        }
        if exclude
            .iter()
            .any(|(eid, rref)| *eid == id && rref == &latest.msg_ref)
        {
            continue;
        }

        let unreviewed_indices: Vec<usize> = eligible
            .into_iter()
            .filter(|&idx| reviewed_pos.is_none_or(|pos| idx > pos))
            .collect();
        let masked_replies: Vec<String> = unreviewed_indices
            .iter()
            .map(|&idx| {
                replace_internal_ids(&rows[idx].text, |mid| lookup_any(conn, mid), "（某人）")
            })
            .collect();
        let has_substantive_reply = masked_replies.iter().any(|t| !looks_deferral(Some(t)));
        let has_non_postponement_reply =
            masked_replies.iter().any(|t| !looks_postponement(Some(t)));
        let needs_answer = level != "watch"
            || kind == "decision"
            || event.iter().any(|m| looks_like_question(&m.text));

        out.push(Review {
            event_id: id,
            chat: chat
                .and_then(|c| lookup_name(conn, "chat", &c))
                .unwrap_or_else(|| "某会话".to_owned()),
            asker: actor
                .and_then(|a| lookup_name(conn, "person", &a))
                .unwrap_or_else(|| "某人".to_owned()),
            summary,
            reply_ref: latest.msg_ref.clone(),
            reply_text: masked_replies.join("\n"),
            needs_answer,
            has_substantive_reply,
            has_non_postponement_reply,
        });
    }
    Ok(out)
}

/// The model's verdict on the reviews: settled (and passing the deferral / postponement fallback
/// appropriate to whether the event owes an answer) → done; anything else stays open and remembers
/// the latest reply it was judged on.
fn apply_reviews(
    tx: &WriteTx<'_>,
    reviews: &[Review],
    settled: &[usize],
) -> Result<usize, TriageError> {
    let mut closed = 0;
    for (i, r) in reviews.iter().enumerate() {
        let allow_settle = if r.needs_answer {
            r.has_substantive_reply
        } else {
            r.has_non_postponement_reply
        };
        if settled.contains(&i) && allow_settle {
            let updated = tx
                .prepare_cached(
                    "UPDATE events SET state = 'done', done_at = ?2, done_by = 'owner@' || source
                     WHERE id = ?1 AND state IN ('open', 'seen')",
                )?
                .execute(params![r.event_id, tx.now()])?;
            if updated > 0 {
                closed += updated;
                tx.emit(
                    EntityKind::Waiting,
                    &format!("event:{}", r.event_id),
                    ChangeOp::Delete,
                )?;
            }
        } else {
            tx.prepare_cached("UPDATE events SET reviewed_ref = ?2 WHERE id = ?1")?
                .execute(params![r.event_id, r.reply_ref])?;
        }
    }
    Ok(closed)
}

/// Whether there is any work excluding `exclude_msgs` and `exclude_reviews` that would actually
/// invoke the model (a non-owner pending message or an un-isolated pending review).
fn has_provable_work(
    conn: &rusqlite::Connection,
    exclude_msgs: &[i64],
    exclude_reviews: &BTreeSet<ReviewKey>,
) -> Result<bool, TriageError> {
    let excluded_json = serde_json::to_string(exclude_msgs).unwrap_or_else(|_| "[]".to_owned());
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
    Ok(!load_reviews(conn, exclude_reviews)?.is_empty())
}

/// Up to `limit` pending messages (excluding every id in `exclude`), the owner's messages in the
/// same chats as context (DM replies are stored `skipped` but the model must see them), and the
/// chats' messages for the "answered" rule.
///
/// F2: `view` only includes owner messages that actually appear in `batch` (shown in the prompt),
/// so `owner_replied_after`, the prompt annotation and in-batch `event_answered` are always
/// consistent with what the model sees; later owner replies past `LIMIT` or `CONTEXT_MAX` are
/// handled after storage by `close_answered` / `load_reviews`. Non-owner messages remain in `view`
/// so soft answers still detect an asker speaking again afterwards.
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
    let mut since: HashMap<(String, String), i64> = HashMap::new();
    for r in &pending {
        let e = since
            .entry((r.msg.surface.clone(), r.msg.chat_ref.clone()))
            .or_insert(r.msg.ts);
        *e = (*e).min(r.msg.ts);
    }
    let pending_ids: HashSet<i64> = pending.iter().map(|r| r.id).collect();
    let mut all_chat_rows: Vec<Row> = Vec::new();
    let mut context: Vec<Row> = Vec::new();
    for ((surface, chat), t) in &since {
        for r in chat_view(conn, surface, chat, t - CONTEXT_BEFORE_MS)? {
            if r.msg.from_owner && !r.pending && !pending_ids.contains(&r.id) {
                context.push(Row {
                    id: r.id,
                    msg: r.msg.clone(),
                    text: r.text.clone(),
                    pending: false,
                });
            }
            all_chat_rows.push(r);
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
    let in_batch_ids: HashSet<i64> = rows.iter().map(|(r, _)| r.id).collect();
    let view: Vec<ChatMsg> = all_chat_rows
        .into_iter()
        .filter(|r| !r.msg.from_owner || in_batch_ids.contains(&r.id))
        .map(|r| r.msg)
        .collect();
    let batch = rows
        .into_iter()
        .map(|(r, context_only)| {
            let chat = lookup_name(conn, "chat", &r.msg.chat_ref).unwrap_or_else(|| {
                if r.msg.surface == "feishu_mail" {
                    "工作邮箱"
                } else if r.msg.p2p {
                    "私聊"
                } else {
                    "某群"
                }
                .to_owned()
            });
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
                    .is_some_and(|p| replies_to_owner(conn, &r.msg.surface, p));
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

/// Round-robin single-suspect load when no other provable work remains (F3): picks the first
/// suspect row strictly after `cursor` (wrapping around) and excludes every other suspect so a
/// bad message in front cannot starve a recovered message behind it.
fn pick_fallback_suspect(
    conn: &rusqlite::Connection,
    owner: Option<&str>,
    suspect_ids: &[i64],
    cursor: Option<i64>,
) -> rusqlite::Result<Option<FallbackBatch>> {
    if suspect_ids.is_empty() {
        return Ok(None);
    }
    let start = cursor
        .and_then(|cur| suspect_ids.iter().position(|&id| id > cur))
        .unwrap_or(0);
    for offset in 0..suspect_ids.len() {
        let picked = suspect_ids[(start + offset) % suspect_ids.len()];
        let exclude_others: Vec<i64> = suspect_ids
            .iter()
            .copied()
            .filter(|&id| id != picked)
            .collect();
        let (b, v) = load_batch(conn, 1, owner, &exclude_others)?;
        if b.iter().any(|m| !m.context_only && m.row == picked) {
            return Ok(Some((picked, b, v)));
        }
    }
    Ok(None)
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
                suspect_cursor: None,
                split_mode: SplitMode::Combined,
                review_size: usize::MAX,
                bad_reviews: BTreeSet::new(),
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Failures> {
        self.failures.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// One pass: close answered events, triage up to `batch` pending messages (and let the model judge
    /// earlier reply / decide events the owner has answered since), close again.
    pub async fn run_once(&self) -> Result<TriageReport, TriageError> {
        self.run_once_with_overrides(self.cfg.batch, self.cfg.tz_offset_min)
            .await
    }

    /// Like [`Self::run_once`], using hot-reloaded `max_batch` and `tz_offset_min`.
    pub async fn run_once_with_overrides(
        &self,
        max_batch: usize,
        tz_offset_min: i32,
    ) -> Result<TriageReport, TriageError> {
        let max_batch = max_batch.max(1);
        let (limit, deferred, suspect_ids, suspect_cursor, split_mode, review_limit, bad_reviews) = {
            let st = self.state();
            (
                st.size.min(max_batch),
                st.next_try.is_some_and(|t| Instant::now() < t),
                st.suspects.keys().copied().collect::<Vec<i64>>(),
                st.suspect_cursor,
                st.split_mode,
                st.review_size,
                st.bad_reviews.clone(),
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
        let (batch, view, reviews, effective_mode, reviews_truncated, proving, fallback_picked) =
            self.store
                .read(move |c| {
                    let owner = owner_ref(c, owner_cfg.as_deref())?;
                    let load_r =
                        |c: &rusqlite::Connection| -> Result<(Vec<Review>, bool), TriageError> {
                            let mut r = load_reviews(c, &bad_reviews)?;
                            let truncated = r.len() > review_limit;
                            r.truncate(review_limit);
                            Ok((r, truncated))
                        };
                    let (mut batch, mut view, reviews, mut mode, mut truncated) = match split_mode {
                        SplitMode::Combined => {
                            let (b, v) = load_batch(c, limit, owner.as_deref(), &excluded)?;
                            let (r, trunc) = load_r(c)?;
                            (b, v, r, SplitMode::Combined, trunc)
                        }
                        SplitMode::BatchOnly => {
                            let (b, v) = load_batch(c, limit, owner.as_deref(), &excluded)?;
                            if b.iter().any(|m| !m.context_only) {
                                (b, v, vec![], SplitMode::BatchOnly, false)
                            } else {
                                let (r, trunc) = load_r(c)?;
                                (vec![], vec![], r, SplitMode::ReviewsOnly, trunc)
                            }
                        }
                        SplitMode::ReviewsOnly => {
                            let (r, trunc) = load_r(c)?;
                            if !r.is_empty() {
                                (vec![], vec![], r, SplitMode::ReviewsOnly, trunc)
                            } else {
                                let (b, v) = load_batch(c, limit, owner.as_deref(), &excluded)?;
                                (b, v, vec![], SplitMode::Combined, false)
                            }
                        }
                    };
                    // Nothing else pending at all (and no un-isolated reviews to prove the model on):
                    // rotate through `suspects` one by one (F3; never given up without another batch
                    // succeeding on a real model call).
                    let mut proving = !excluded.is_empty();
                    let mut fallback_picked = None;
                    if proving && reviews.is_empty() && batch.iter().all(|m| m.context_only) {
                        if let Some((picked, b, v)) =
                            pick_fallback_suspect(c, owner.as_deref(), &excluded, suspect_cursor)?
                        {
                            batch = b;
                            view = v;
                            fallback_picked = Some(picked);
                            mode = SplitMode::Combined;
                            truncated = false;
                        }
                        proving = false;
                    }
                    Ok::<_, TriageError>((
                        batch,
                        view,
                        reviews,
                        mode,
                        truncated,
                        proving,
                        fallback_picked,
                    ))
                })
                .await?;
        {
            let mut st = self.state();
            if effective_mode != split_mode {
                st.split_mode = effective_mode;
            }
            if let Some(picked) = fallback_picked {
                st.suspect_cursor = Some(picked);
            }
        }
        let real = batch.iter().filter(|m| !m.context_only).count();
        if real == 0 && reviews.is_empty() {
            if !suspect_ids.is_empty() {
                let mut st = self.state();
                st.suspects.clear();
                st.suspect_cursor = None;
            }
            return Ok(report);
        }
        report.messages = real;
        report.reviewed = reviews.len();
        let needs_model =
            !reviews.is_empty() || batch.iter().any(|m| !m.msg.from_owner && !m.context_only);
        // Tier 4 catalog: only when the model is called. A failed read only loses the hint.
        let projects = if needs_model {
            match self
                .store
                .read(|c| Ok::<_, TriageError>(load_project_hints(c)?))
                .await
            {
                Ok(p) => p,
                Err(e) => {
                    warn!(error = %e, "loading the project catalog for triage failed; triaging without it");
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        let answer = if needs_model {
            let role = self.roles.current().resolve(RoleName::Triage);
            let prompt = build_prompt_full(&batch, &reviews, &projects, tz_offset_min);
            let call = tokio::time::timeout(self.cfg.agent_timeout, self.agent.run(&role, &prompt));
            match call.await {
                Ok(Ok(a)) => Some(a),
                Ok(Err(e)) => return Err(self.failed(e, &batch, &reviews).await),
                Err(_) => {
                    let e = TriageError::Agent("timed out".into());
                    return Err(self.failed(e, &batch, &reviews).await);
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
        let mut proposed = match propose(answer.as_deref(), &batch, &view, |id| {
            names.iter().find(|(r, _)| r == id).map(|(_, d)| d.clone())
        }) {
            Ok(p) => p,
            Err(e) => return Err(self.failed(e, &batch, &reviews).await),
        };
        scrub_project_ids(&mut proposed, &projects);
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
            if batch.iter().any(|m| !m.msg.from_owner && !m.context_only) {
                st.size = (st.size * 2).min(max_batch);
            }
            if !reviews.is_empty() && st.review_size < usize::MAX {
                st.review_size = st.review_size.saturating_mul(2);
            }
            st.split_mode = match effective_mode {
                SplitMode::BatchOnly => SplitMode::ReviewsOnly,
                SplitMode::ReviewsOnly if reviews_truncated => SplitMode::ReviewsOnly,
                SplitMode::ReviewsOnly => {
                    st.review_size = usize::MAX;
                    SplitMode::Combined
                }
                SplitMode::Combined => SplitMode::Combined,
            };
            if proving {
                st.suspect_cursor = None;
                std::mem::take(&mut st.suspects).into_values().collect()
            } else {
                // A fallback retry on a suspect succeeded: model recovered; release the rest to be
                // retried normally (F3).
                st.suspects.clear();
                st.suspect_cursor = None;
                vec![]
            }
        } else {
            vec![]
        };
        report.events_floor = proposed.iter().filter(|(e, a)| e.floor && !a).count();
        if !batch.is_empty() {
            let (open, done, skipped) = self
                .store
                .write(move |tx| write_results(tx, &batch, &view, &proposed))
                .await?;
            report.events_open = open;
            report.events_done += done;
            report.skipped = skipped;
        }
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
    /// answer counts against the batch:
    /// - If both pending messages and reviews were in the call (F1), split into pure-batch then
    ///   pure-reviews instead of tainting messages into `suspects`.
    /// - Pure-message failures halve `size`, and only when `reviews.is_empty() && real.len() == 1`
    ///   is a single message added to `suspects`.
    /// - Pure-review failures halve `review_size`, and a single review that keeps failing alone is
    ///   isolated into `bad_reviews` (event stays `open`, logged) so it never blocks new messages.
    ///
    /// Exponential backoff is cleared only when provable un-isolated work actually remains.
    async fn failed(
        &self,
        e: TriageError,
        batch: &[BatchMessage],
        reviews: &[Review],
    ) -> TriageError {
        let mut check_provable: Option<(Vec<i64>, BTreeSet<ReviewKey>)> = None;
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
            if !real.is_empty() && !reviews.is_empty() {
                // F1: split combined batch+reviews call so a broken review never taints messages.
                st.split_mode = SplitMode::BatchOnly;
                st.next_try = None;
                warn!(
                    error = %e,
                    messages = real.len(),
                    reviews = reviews.len(),
                    "triage combined batch+reviews output keeps breaking; splitting into pure batch then pure reviews"
                );
            } else if reviews.is_empty() && real.len() > 1 {
                st.size = (real.len() / 2).max(1);
                warn!(error = %e, size = st.size, "triage output keeps breaking; halving the batch");
            } else if reviews.is_empty() && real.len() == 1 {
                let m = real[0];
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
                    check_provable = Some((
                        st.suspects.keys().copied().collect(),
                        st.bad_reviews.clone(),
                    ));
                }
            } else if real.is_empty() && reviews.len() > 1 {
                st.review_size = (reviews.len() / 2).max(1);
                warn!(
                    error = %e,
                    review_size = st.review_size,
                    "triage output keeps breaking on reviews; halving the review batch"
                );
            } else if real.is_empty() && reviews.len() == 1 {
                let r = &reviews[0];
                let newly_isolated = st.bad_reviews.insert((r.event_id, r.reply_ref.clone()));
                warn!(
                    error = %e,
                    event_id = r.event_id,
                    bad_reviews = st.bad_reviews.len(),
                    "triage output breaks on one review; isolating it while keeping the event open"
                );
                st.review_size = usize::MAX;
                st.split_mode = SplitMode::Combined;
                if newly_isolated {
                    check_provable = Some((
                        st.suspects.keys().copied().collect(),
                        st.bad_reviews.clone(),
                    ));
                }
            }
        }
        if let Some((excluded_msgs, excluded_reviews)) = check_provable {
            let has_provable = self
                .store
                .read(move |c| has_provable_work(c, &excluded_msgs, &excluded_reviews))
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

/// Active projects for the triage prompt (Tier 4): display name, a short summary and the file's
/// aliases, internal ids scrubbed. Projects carry no `self/` or birth data, and nothing else is read.
pub fn load_project_hints(c: &rusqlite::Connection) -> rusqlite::Result<Vec<TriageProjectHint>> {
    let clean = |t: &str| {
        replace_internal_ids(t, |_| None, "…")
            .replace(['\n', '\r'], " ")
            .trim()
            .to_owned()
    };
    let mut stmt = c.prepare_cached(
        "SELECT id, name, summary, config_json FROM projects
         WHERE archived_at IS NULL ORDER BY updated_at DESC, id LIMIT ?1",
    )?;
    let rows = stmt.query_map([PROJECT_CATALOG_MAX as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, name, summary, config) = row?;
        let name = clean(&name);
        if name.is_empty() || contains_internal_id(&id) {
            continue;
        }
        let summary = summary
            .map(|s| truncate_chars(&clean(&s), PROJECT_SUMMARY_MAX))
            .filter(|s| !s.is_empty());
        let aliases = config
            .as_deref()
            .map(project_aliases)
            .unwrap_or_default()
            .iter()
            .map(|a| clean(a))
            .filter(|a| a.chars().count() >= ALIAS_MIN_CHARS)
            .collect();
        out.push(TriageProjectHint {
            id,
            name,
            summary,
            aliases,
        });
    }
    Ok(out)
}

/// A project id the model wrote into a summary anyway becomes the project's name (ids are handles,
/// not text a person reads).
fn scrub_project_ids(proposed: &mut [(ProposedEvent, bool)], projects: &[TriageProjectHint]) {
    for (e, _) in proposed.iter_mut() {
        for h in projects {
            if e.summary.contains(&h.id) {
                e.summary = e.summary.replace(&h.id, &h.name);
            }
        }
    }
}

fn active_project(tx: &WriteTx<'_>, id: &str) -> rusqlite::Result<bool> {
    Ok(tx
        .prepare_cached("SELECT 1 FROM projects WHERE id = ?1 AND archived_at IS NULL")?
        .query_row([id], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Tiers 1–3 of project attribution, cached for one [`write_results`] call.
#[derive(Default)]
struct ProjectResolver {
    chats: HashMap<String, Option<String>>,
    /// `(project id, aliases)` of active projects, loaded on first need.
    aliases: Option<Vec<(String, Vec<String>)>>,
    /// Events where a project alias appeared only inside an @name token. Tier 4 must not reinsert the
    /// same model guess after the deterministic pass rejected that weak evidence.
    at_name_only: HashSet<String>,
}

impl ProjectResolver {
    /// Tier 1 is the chat's binding, tier 2 the one project whose file lists the chat's display name
    /// (bound on the way, so the next pass is tier 1), both in
    /// [`crate::config::bindings::project_for_chat`]. Tier 3, for work events: the one project whose
    /// alias the summary, the cited messages or the chat name mention. Several projects claiming an
    /// event is no answer: tier 4 (the model) decides.
    fn event_text(batch: &[BatchMessage], e: &ProposedEvent) -> String {
        let first = &batch[e.msgs[0]];
        let mut text = format!("{}\n{}", e.summary, first.chat);
        for i in &e.msgs {
            text.push('\n');
            text.push_str(&batch[*i].text);
        }
        text
    }

    fn deterministic(
        &mut self,
        tx: &WriteTx<'_>,
        batch: &[BatchMessage],
        e: &ProposedEvent,
    ) -> rusqlite::Result<Option<String>> {
        let first = &batch[e.msgs[0]];
        self.at_name_only.clear();
        let chat = match self.chats.get(&first.msg.chat_ref) {
            Some(p) => p.clone(),
            None => {
                let p = crate::config::bindings::project_for_chat(tx, &first.msg.chat_ref)?;
                self.chats.insert(first.msg.chat_ref.clone(), p.clone());
                p
            }
        };
        if chat.is_some() || e.domain != "work" {
            return Ok(chat);
        }
        if self.aliases.is_none() {
            self.aliases = Some(active_project_aliases(tx)?);
        }
        let aliases = self.aliases.as_deref().unwrap_or_default();
        if aliases.is_empty() {
            return Ok(None);
        }
        let text = Self::event_text(batch, e);
        let hits: Vec<&String> = aliases
            .iter()
            .filter(|(_, al)| al.iter().any(|a| mentions_alias_outside_at_name(&text, a)))
            .map(|(id, _)| id)
            .collect();
        if hits.is_empty() {
            for (id, al) in aliases {
                if al.iter().any(|a| mentions_alias(&text, a)) {
                    self.at_name_only.insert(id.clone());
                }
            }
        }
        Ok(match hits.as_slice() {
            [one] => Some((*one).clone()),
            _ => None,
        })
    }
}

fn active_project_aliases(tx: &WriteTx<'_>) -> rusqlite::Result<Vec<(String, Vec<String>)>> {
    let rows: Vec<(String, String)> = tx
        .prepare_cached(
            "SELECT id, config_json FROM projects
             WHERE archived_at IS NULL AND config_json IS NOT NULL",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, cfg)| {
            let al: Vec<String> = project_aliases(&cfg)
                .into_iter()
                .filter(|a| a.chars().count() >= ALIAS_MIN_CHARS)
                .collect();
            (!al.is_empty()).then_some((id, al))
        })
        .collect())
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
    let mut resolver = ProjectResolver::default();
    let mut touched: BTreeSet<String> = BTreeSet::new();
    for (e, answered) in proposed {
        let first = &batch[e.msgs[0]];
        let project_id = match resolver.deterministic(tx, batch, e)? {
            Some(p) => Some(p),
            // Tier 4: the model's reading of the conversation, for work only and only a live project.
            None => match e.project.as_deref() {
                Some(p)
                    if e.domain == "work"
                        && !resolver.at_name_only.contains(p)
                        && active_project(tx, p)? =>
                {
                    Some(p.to_owned())
                }
                _ => None,
            },
        };
        let rows: Vec<i64> = e.msgs.iter().map(|i| batch[*i].row).collect();
        // Already answered: recorded for the ledger, never shown as something to chase.
        let state = if *answered { "done" } else { "open" };
        // If the model kept a watch / reply / decide event open after already seeing the latest
        // owner reply in this batch, remember that reply so the next pass does not re-ask about
        // the same text.
        let reviewed_ref: Option<&str> = if !*answered && NEEDS_REVIEW.contains(&e.level.as_str()) {
            let msgs: Vec<&ChatMsg> = e.msgs.iter().map(|i| &batch[*i].msg).collect();
            answering(&msgs, view)
                .filter(|o| batch.iter().any(|b| b.msg.msg_ref == o.msg_ref))
                .map(|o| o.msg_ref.as_str())
        } else {
            None
        };
        let event_source = if first.msg.surface == "feishu_mail" {
            "email"
        } else {
            first.msg.surface.as_str()
        };
        let done_by = answered.then(|| format!("owner@{event_source}"));
        let n = tx
            .prepare_cached(
                "INSERT INTO events(source, ref, chat_ref, actor_ref, kind, level, summary, domain, state, done_at,
                                    done_by, msg_ids_json, reviewed_ref, created_at, project_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(source, ref) DO NOTHING",
            )?
            .execute(params![
                event_source,
                first.msg.msg_ref,
                first.msg.chat_ref,
                first.msg.sender_ref,
                e.kind,
                e.level,
                e.summary,
                e.domain,
                state,
                answered.then_some(now),
                done_by,
                serde_json::to_string(&rows).map_err(StoreError::from)?,
                reviewed_ref,
                now,
                project_id,
            ])?;
        if n == 0 {
            continue;
        }
        let event_id = tx.last_insert_rowid();
        if !*answered && matches!(e.level.as_str(), "reply" | "decide") {
            tx.emit(
                EntityKind::Waiting,
                &format!("event:{event_id}"),
                ChangeOp::Upsert,
            )?;
        }
        if let Some(p) = &project_id {
            touched.insert(p.clone());
        }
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
    // Project activity and timelines refresh live on clients.
    for p in &touched {
        tx.emit(EntityKind::Project, p, ChangeOp::Upsert)?;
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
    /// Messages in the digest window still waiting for triage (`triage_status = 'pending'`).
    pub pending: usize,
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
             FROM messages
             WHERE ts >= ?1 AND ts < ?2 AND triage_status IN ('done', 'skipped')",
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
    let pending: usize = conn.query_row(
        "SELECT count(*) FROM messages WHERE ts >= ?1 AND ts < ?2 AND triage_status = 'pending'",
        params![since_ms, until_ms],
        |r| Ok(r.get::<_, i64>(0)?.max(0) as usize),
    )?;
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
    if pending > 0 {
        let _ = write!(text, "另有 {pending} 条消息待分拣。");
    }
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
        pending,
    })
}
