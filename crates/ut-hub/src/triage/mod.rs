//! Triage: turn pending channel messages into「我会去追的事」(events), 12 §6 / S11.
//!
//! The model call is not made here: the `triage` role in `roles.yaml` names an agent (12 §2.1), and the hub
//! hands it a one-shot prompt through [`TriageAgent`] (hub-core implements it over a node; tests use a
//! scripted fake). Everything around the call is deterministic and enforces §6 regardless of the model:
//!
//! 1. 回过的不提醒 — before and after the call, an event whose chat has an owner message after the event's
//!    last message is `done` (`done_by = owner@feishu`); that includes owner messages that only arrived by
//!    backfill after a reconnect.
//! 2. 不出现内部 ID — the model only ever sees names (ids are replaced before the prompt), and every summary
//!    is scrubbed again on the way into the db and into the digest.
//! 3. 闲聊不立事、粒度合理 — the prompt asks for events at "would I chase this" granularity; messages the
//!    model does not put in an event are `skipped`, a message can belong to one event only.
//! 4. 只写确实发生的 — an event must cite messages of this batch; citations outside it are dropped, an
//!    event with none left is dropped. The digest is built only from stored events and says which chats and
//!    people were read.

pub mod eval;

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;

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

/// A message as the model sees it: names only, no ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchMessage {
    /// `messages.id` (0 in offline evaluation).
    pub row: i64,
    /// Source ref; stays in the hub, never goes into the prompt.
    pub msg_ref: String,
    pub chat_ref: String,
    pub sender_ref: String,
    pub chat: String,
    pub sender: String,
    pub ts: i64,
    pub text: String,
    /// Sent by the owner: context only, never part of an event.
    pub from_owner: bool,
    /// The owner spoke in this chat after this message (anywhere we can see, backfill included).
    pub owner_replied_after: bool,
}

/// A validated event, indices into the batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedEvent {
    pub msgs: Vec<usize>,
    pub kind: String,
    pub level: String,
    pub summary: String,
    pub domain: String,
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
        let who = if m.from_owner {
            "本人".to_owned()
        } else {
            m.sender.clone()
        };
        let note = if !m.from_owner && m.owner_replied_after {
            "（本人已在后面回过）"
        } else {
            ""
        };
        let _ = writeln!(
            p,
            "[{i}] {} {} / {who}{note}：{}",
            clock(m.ts, tz_offset_min),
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
            .filter(|i| batch.get(*i).is_some_and(|m| !m.from_owner))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|i| !used.contains(i))
            .collect();
        msgs.sort_unstable();
        if msgs.is_empty() {
            continue;
        }
        used.extend(&msgs);
        let kind = if KINDS.contains(&e.kind.as_str()) {
            e.kind
        } else {
            "info".to_owned()
        };
        let level = if LEVELS.contains(&e.level.as_str()) {
            e.level
        } else {
            "fyi".to_owned()
        };
        let domain = if e.domain == "personal" {
            "personal"
        } else {
            "work"
        }
        .to_owned();
        let mut summary = replace_internal_ids(e.summary.trim(), &mut resolve, "（未解析的对象）");
        if summary.trim().is_empty() {
            // Fall back to what was said, not to anything inferred.
            let first = &batch[msgs[0]];
            summary = format!("{}：{}", first.sender, truncate_chars(&first.text, 60));
        }
        out.push(ProposedEvent {
            msgs,
            kind,
            level,
            summary: truncate_chars(summary.trim(), SUMMARY_MAX),
            domain,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct TriageConfig {
    /// Pending messages per model call ※.
    pub batch: usize,
    /// Instance timezone for clock times in the prompt and digest ※ (UTC+8).
    pub tz_offset_min: i32,
}

impl Default for TriageConfig {
    fn default() -> Self {
        Self {
            batch: 50,
            tz_offset_min: 8 * 60,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriageReport {
    pub messages: usize,
    pub events_open: usize,
    /// Created already `done` because the owner had replied, or closed this pass by an owner reply.
    pub events_done: usize,
    pub skipped: usize,
}

pub struct Triage {
    store: Store,
    agent: std::sync::Arc<dyn TriageAgent>,
    roles: RolesHandle,
    pub cfg: TriageConfig,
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

/// "The owner answered message `x`" for an owner message `o` (SQL over aliases `o`, `x`): `o` comes later in
/// the same chat and either replies to `x` or sits in its thread, or @-mentions `x`'s sender, or the chat is
/// one-to-one. Merely speaking later in a busy group does not count: that would silence unrelated asks.
const ANSWERED_BY: &str =
    "o.surface = x.surface AND o.chat_ref = x.chat_ref AND o.sender_kind = 'owner' AND o.ts > x.ts
   AND (o.thread_ref = x.msg_ref
        OR (o.thread_ref IS NOT NULL AND o.thread_ref = x.thread_ref)
        OR json_extract(x.media_json, '$.chat_type') = 'p2p'
        OR EXISTS (SELECT 1 FROM names n WHERE n.kind = 'person' AND n.ref = x.sender_ref
                   AND instr(o.text, '@' || n.display) > 0))";

/// Owner replies close events (§6-1): any of the event's messages answered by a later owner message,
/// wherever it came from (live, or backfill after a reconnect).
pub fn close_answered(tx: &WriteTx<'_>) -> rusqlite::Result<usize> {
    tx.prepare_cached(&format!(
        "UPDATE events SET state = 'done', done_at = ?1, done_by = 'owner@' || source
         WHERE state IN ('open', 'seen')
           AND EXISTS (
             SELECT 1 FROM messages x, messages o
             WHERE x.id IN (SELECT value FROM json_each(events.msg_ids_json)) AND {ANSWERED_BY})"
    ))?
    .execute([tx.now()])
}

fn load_batch(conn: &rusqlite::Connection, limit: usize) -> rusqlite::Result<Vec<BatchMessage>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT x.id, x.msg_ref, x.chat_ref, x.sender_ref, x.sender_kind, x.ts, x.text,
                EXISTS(SELECT 1 FROM messages o WHERE {ANSWERED_BY}),
                json_extract(x.media_json, '$.chat_type')
         FROM messages x
         WHERE x.triage_status = 'pending'
         ORDER BY x.ts, x.id LIMIT ?1"
    ))?;
    let rows = stmt
        .query_map([limit as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, bool>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .map(
            |(row, msg_ref, chat_ref, sender_ref, kind, ts, text, replied, chat_type)| {
                let chat = lookup_name(conn, "chat", &chat_ref).unwrap_or_else(|| {
                    if chat_type.as_deref() == Some("p2p") {
                        "私聊".to_owned()
                    } else {
                        "某群".to_owned()
                    }
                });
                let sender =
                    lookup_name(conn, "person", &sender_ref).unwrap_or_else(|| "某人".to_owned());
                let text = replace_internal_ids(&text, |id| lookup_any(conn, id), "（某人）");
                BatchMessage {
                    row,
                    msg_ref,
                    chat_ref,
                    sender_ref,
                    chat,
                    sender,
                    ts,
                    text,
                    from_owner: kind == "owner",
                    owner_replied_after: replied,
                }
            },
        )
        .collect())
}

impl Triage {
    pub fn new(
        store: Store,
        agent: std::sync::Arc<dyn TriageAgent>,
        roles: RolesHandle,
        cfg: TriageConfig,
    ) -> Self {
        Self {
            store,
            agent,
            roles,
            cfg,
        }
    }

    /// One pass: close answered events, triage up to `batch` pending messages, close again.
    pub async fn run_once(&self) -> Result<TriageReport, TriageError> {
        let mut report = TriageReport {
            events_done: self
                .store
                .write(|tx| Ok::<_, TriageError>(close_answered(tx)?))
                .await?,
            ..TriageReport::default()
        };
        let limit = self.cfg.batch;
        let batch = self
            .store
            .read(move |c| Ok::<_, TriageError>(load_batch(c, limit)?))
            .await?;
        if batch.is_empty() {
            return Ok(report);
        }
        report.messages = batch.len();
        let proposed = if batch.iter().all(|m| m.from_owner) {
            vec![]
        } else {
            let role = self.roles.current().resolve(RoleName::Triage);
            let prompt = build_prompt(&batch, self.cfg.tz_offset_min);
            let answer = self.agent.run(&role, &prompt).await?;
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
            validate(&answer, &batch, |id| {
                names.iter().find(|(r, _)| r == id).map(|(_, d)| d.clone())
            })?
        };
        let (open, done, skipped) = self
            .store
            .write(move |tx| write_results(tx, &batch, &proposed))
            .await?;
        report.events_open = open;
        report.events_done += done;
        report.skipped = skipped;
        report.events_done += self
            .store
            .write(|tx| Ok::<_, TriageError>(close_answered(tx)?))
            .await?;
        info!(?report, "triage pass");
        Ok(report)
    }
}

fn write_results(
    tx: &WriteTx<'_>,
    batch: &[BatchMessage],
    proposed: &[ProposedEvent],
) -> Result<(usize, usize, usize), TriageError> {
    let now = tx.now();
    let (mut open, mut done) = (0, 0);
    let mut in_event: HashSet<usize> = HashSet::new();
    for e in proposed {
        let first = &batch[e.msgs[0]];
        let rows: Vec<i64> = e.msgs.iter().map(|i| batch[*i].row).collect();
        // Already answered: recorded for the ledger, never shown as something to chase.
        let answered = e.msgs.iter().all(|i| batch[*i].owner_replied_after);
        let state = if answered { "done" } else { "open" };
        let n = tx
            .prepare_cached(
                "INSERT INTO events(source, ref, chat_ref, actor_ref, kind, level, summary, domain, state, done_at,
                                    done_by, msg_ids_json, created_at)
                 VALUES ('feishu', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(source, ref) DO NOTHING",
            )?
            .execute(params![
                first.msg_ref,
                first.chat_ref,
                first.sender_ref,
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
        if answered {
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
        if !in_event.contains(&i) {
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
