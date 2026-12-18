//! Feishu → `ut.db`: every chat message lands in `messages` (for triage and search) before the event is
//! acked; the owner's DMs also become a `kind = user` input on the main lane through
//! [`crate::lane::post_in_tx`] (12 §6: DMs still reach the main agent; the dispatcher wakes on the commit). After a reconnect, [`Backfiller`] lists each chat's history for the outage
//! window because Feishu does not redeliver (log.md P3).
//!
//! Idempotent by construction: `messages UNIQUE(surface, msg_ref)` absorbs the same message arriving
//! live, re-sent by Feishu, and again from backfill; the input row is keyed on the message row.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use tracing::{debug, info, warn};

use crate::feishu::FeishuError;
use crate::feishu::client::{ReconnectBackfillHook, ReconnectContext};
use crate::feishu::event::{CardActionTrigger, EventHandler, EventHeader, FeishuEvent};
use crate::feishu::message::{IncomingMessage, MENTION_ALL};
use crate::feishu::openapi::{BoxFut, MessageHistory};
use crate::feishu::redact::Redactor;
use crate::lane::{
    GROUP_SOURCE, InputKind, InputPayload, LaneError, LaneEvent, ensure_main_lane, post_in_tx,
};
use crate::store::{Store, StoreError, WriteTx, now_ms};
use ut_protocol::api::types::{LaneId, Origin, OriginKind};

pub const SURFACE: &str = "feishu";
/// Main conversation lane (12 §6: DMs go to the main agent).
pub const MAIN_LANE: &str = crate::lane::MAIN_LANE;
/// Re-read this much before the drop: events in flight when the socket died may never have been acked.
pub const DEFAULT_BACKFILL_SLACK: Duration = Duration::from_secs(30);
/// Startup catch-up never reaches further back than this ※ (the 30-day re-read is the init job's).
pub const DEFAULT_MAX_LOOKBACK: Duration = Duration::from_secs(24 * 3600);
/// Stop paging a chat after this many pages; a burst that big is a re-read job, not a catch-up.
const MAX_PAGES_PER_CHAT: usize = 200;
/// Backfill windows end this far past "now": the host clock may lag Feishu's, and a message sent at
/// the reconnect instant must not fall outside. Re-reading is free (rows dedupe on `msg_ref`).
const END_SLACK_S: i64 = 60;
/// Chats that failed in a startup catch-up are tried again after these delays.
pub const STARTUP_RETRY: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(120),
];
/// Same after a reconnect, kept short: the hooks after the backfill (card re-push) wait for it.
pub const OUTAGE_RETRY: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(10)];

#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Feishu(#[from] FeishuError),
    #[error(transparent)]
    Lane(#[from] LaneError),
}

impl From<rusqlite::Error> for IngestError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(StoreError::Sqlite(e))
    }
}

/// Card button clicks (`card.action.trigger`). The outbox / approval side implements this; the
/// return value is the immediate card response embedded in the ack.
pub trait CardActionSink: Send + Sync {
    fn on_card_action(
        &self,
        header: EventHeader,
        action: CardActionTrigger,
    ) -> BoxFut<'_, Result<Option<Value>, FeishuError>>;

    /// The click's result arrived after the ack went out (`failed` = the work errored): what to put on
    /// the clicked message now. The default shows the card the work returned (or a generic "click
    /// again" notice on failure).
    fn late_card<'a>(
        &'a self,
        _action: &'a CardActionTrigger,
        _failed: bool,
    ) -> BoxFut<'a, LateCard> {
        Box::pin(async { LateCard::Default })
    }
}

/// [`CardActionSink::late_card`]'s answer.
#[derive(Debug, Clone, PartialEq)]
pub enum LateCard {
    /// Put this card on the clicked message.
    Show(Value),
    /// The card from the work's own response; on failure a generic "click again" notice.
    Default,
    /// Do not touch the message (it is not one of ours, or the click was not for it).
    Leave,
}

/// Until approvals are wired: ack clicks with no card change.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopCardSink;

impl CardActionSink for NoopCardSink {
    fn on_card_action(
        &self,
        _header: EventHeader,
        _action: CardActionTrigger,
    ) -> BoxFut<'_, Result<Option<Value>, FeishuError>> {
        Box::pin(async { Ok(None) })
    }
}

/// Instance settings for ingest (from the server's config, never the repo).
#[derive(Debug, Clone)]
pub struct IngestConfig {
    /// Owner's `open_id` under this app. `None`: nothing routes to a lane, everything is triage-only.
    pub owner_open_id: Option<String>,
    /// The owner↔bot DM's `chat_id`, when known. Set: only that chat reaches the main lane. `None`: any
    /// `p2p` chat the owner writes in does — under the bot's own event stream the only p2p chats are its
    /// own, but a history import under another identity would not be.
    pub owner_dm_chat: Option<String>,
    pub main_lane: String,
    /// Configured hub timezone (`hub.yaml tz`), used for owner DM `/rest` / `/normal` commands.
    pub tz: Option<String>,
    /// Bot's own `open_id` (for matching `@bot` mentions in `group_agents`, Issue #507).
    pub bot_open_id: Option<String>,
    /// Bot's display name (fallback `@bot` mention matcher when `bot_open_id` is unset).
    pub bot_name: Option<String>,
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            owner_open_id: None,
            owner_dm_chat: None,
            main_lane: MAIN_LANE.to_owned(),
            tz: None,
            bot_open_id: None,
            bot_name: None,
        }
    }
}

/// Result of storing one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ingested {
    /// `messages.id`.
    pub row: i64,
    /// `false` when the message was already stored (duplicate delivery or backfill overlap).
    pub inserted: bool,
    /// Lane that got a new input, if any.
    pub lane: Option<String>,
}

/// Stores messages and routes owner DMs. Shared by the live handler and backfill.
pub struct Ingest {
    store: Store,
    config: std::sync::RwLock<IngestConfig>,
}

impl Ingest {
    pub fn new(store: Store, config: IngestConfig) -> Self {
        if config.owner_open_id.is_none() {
            warn!("feishu ingest has no owner open_id; DMs will not reach the main lane");
        }
        Self {
            store,
            config: std::sync::RwLock::new(config),
        }
    }

    /// Updates the bot's own `open_id` and display name after boot discovery (`/bot/v3/info`).
    pub fn set_bot_identity(&self, bot_open_id: Option<String>, bot_name: Option<String>) {
        if let Ok(mut cfg) = self.config.write() {
            if bot_open_id.is_some() {
                cfg.bot_open_id = bot_open_id;
            }
            if bot_name.is_some() {
                cfg.bot_name = bot_name;
            }
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    fn snapshot_config(&self) -> IngestConfig {
        self.config
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Stores a live `msg` (one transaction, the lane input included; the dispatcher wakes on commit).
    pub async fn ingest(&self, msg: IncomingMessage) -> Result<Ingested, IngestError> {
        let cfg = self.snapshot_config();
        self.store
            .write(move |tx| store_message(tx, &cfg, &msg, false))
            .await
    }

    /// Stores a history/backfilled `msg` without triggering live-only short commands (`/rest`).
    pub async fn ingest_backfill(&self, msg: IncomingMessage) -> Result<Ingested, IngestError> {
        let cfg = self.snapshot_config();
        self.store
            .write(move |tx| store_message(tx, &cfg, &msg, true))
            .await
    }
}

fn sender_kind(
    tx: &WriteTx<'_>,
    cfg: &IngestConfig,
    msg: &IncomingMessage,
) -> rusqlite::Result<&'static str> {
    if msg.sender_type == "app" {
        return Ok("bot");
    }
    let Some(id) = msg.sender_id.as_deref() else {
        return Ok("other");
    };
    if cfg.owner_open_id.as_deref() == Some(id) {
        return Ok("owner");
    }
    let known = tx
        .prepare_cached("SELECT 1 FROM names WHERE kind = 'person' AND ref = ?1")?
        .exists([id])?;
    Ok(if known { "known" } else { "other" })
}

/// Chat type from earlier messages in the same chat (history items do not carry it).
fn known_chat_type(conn: &rusqlite::Connection, chat_id: &str) -> rusqlite::Result<Option<String>> {
    conn.prepare_cached(
        "SELECT json_extract(media_json, '$.chat_type') FROM messages
         WHERE surface = 'feishu' AND chat_ref = ?1 AND json_extract(media_json, '$.chat_type') IS NOT NULL
         ORDER BY id DESC LIMIT 1",
    )?
    .query_row([chat_id], |r| r.get(0))
    .optional()
}

/// Where a stored message goes: the lane (if any) and the `inputs.source` it is posted under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Route {
    /// `Some` only for the owner's own words in the owner↔bot DM (posted as `kind = user`).
    pub lane: Option<String>,
    /// [`SURFACE`] for a p2p chat; [`GROUP_SOURCE`] for groups and for a chat type nobody knows (the
    /// narrow side: the lane module refuses group input anywhere but a group mirror).
    pub source: &'static str,
}

/// The one place `chat_type` + chat + sender decide routing (#361 review). The owner talking in someone
/// else's DM, a group or an unknown chat is triage material, never `kind = user` on the main lane: that
/// lane's runs read all of `self/`.
pub(crate) fn route(
    cfg: &IngestConfig,
    chat_type: Option<&str>,
    chat_id: &str,
    sender_kind: &str,
) -> Route {
    let p2p = chat_type == Some("p2p");
    let owner_dm = p2p
        && sender_kind == "owner"
        && cfg.owner_dm_chat.as_deref().is_none_or(|dm| dm == chat_id);
    Route {
        lane: owner_dm.then(|| cfg.main_lane.clone()),
        source: if p2p { SURFACE } else { GROUP_SOURCE },
    }
}

/// Max age (10 min) for a live owner DM short command (`/rest` / `/normal`) to flip water level.
const WATER_LEVEL_CMD_MAX_AGE_MS: i64 = 10 * 60 * 1000;

/// Handles an explicit owner DM water-level command (`/rest` / `/normal` or short Chinese phrase).
/// Returns `true` when the message was consumed as a water-level command (so it does not trigger
/// an LLM agent turn). Ignored during backfill or if older than 10 min / older than current state.
fn maybe_handle_owner_dm_water_level(
    tx: &WriteTx<'_>,
    cfg: &IngestConfig,
    msg: &IncomingMessage,
    text: &str,
    is_backfill: bool,
) -> bool {
    let Some(rest) = crate::soul::detect_owner_dm_water_level_command(text) else {
        return false;
    };
    if is_backfill {
        return true;
    }
    let now = tx.now();
    // Synthetic tests may use `create_time_ms == 0`; real Feishu timestamps are epoch ms.
    if msg.create_time_ms > 0 && now.saturating_sub(msg.create_time_ms) > WATER_LEVEL_CMD_MAX_AGE_MS
    {
        return false;
    }
    let current = crate::soul::get_water_level(tx);
    if let crate::push::WaterLevel::Rest { since_ms } = current
        && msg.create_time_ms > 0
        && msg.create_time_ms < since_ms
    {
        return true;
    }
    let tz = crate::soul::resolve_timezone(cfg.tz.as_deref());
    if let Err(e) = crate::soul::set_water_level_in_tx(tx, rest, &tz) {
        warn!(error = %e, rest, "owner DM water-level switch failed");
    }
    true
}

fn store_message(
    tx: &WriteTx<'_>,
    cfg: &IngestConfig,
    msg: &IncomingMessage,
    is_backfill: bool,
) -> Result<Ingested, IngestError> {
    let existing: Option<(i64, Option<String>)> = tx
        .prepare_cached(
            "SELECT id, json_extract(media_json, '$.via')
             FROM messages WHERE surface = 'feishu' AND msg_ref = ?1",
        )?
        .query_row([&msg.message_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((row, via)) = existing {
        // If the user observer somehow captured an owner↔bot DM message before bot WS delivered
        // it (e.g. `owner_dm_chat` was unset on first boot), still deliver the owner's instruction
        // to the main lane and advance `source_cursors` so the instruction is never silently lost.
        if via.as_deref() == Some("user_observer") {
            let chat_type = msg
                .chat_type
                .clone()
                .or_else(|| known_chat_type(tx, &msg.chat_id).ok().flatten())
                .or_else(|| {
                    (cfg.owner_dm_chat.as_deref() == Some(msg.chat_id.as_str()))
                        .then(|| "p2p".to_owned())
                });
            let kind = sender_kind(tx, cfg, msg)?;
            let route = route(cfg, chat_type.as_deref(), &msg.chat_id, kind);
            let now = tx.now();
            tx.prepare_cached(
                "INSERT INTO source_cursors(surface, chat_ref, last_ts, last_msg_ref, updated_at)
                 VALUES ('feishu', ?1, ?2, ?3, ?4)
                 ON CONFLICT(surface, chat_ref) DO UPDATE SET
                   last_msg_ref = CASE WHEN excluded.last_ts >= last_ts THEN excluded.last_msg_ref ELSE last_msg_ref END,
                   last_ts = max(last_ts, excluded.last_ts),
                   updated_at = excluded.updated_at",
            )?
            .execute(params![msg.chat_id, msg.create_time_ms, msg.message_id, now])?;
            let mut lane = None;
            if let Some(target) = route.lane {
                let text = msg.text();
                if maybe_handle_owner_dm_water_level(tx, cfg, msg, &text, is_backfill) {
                    return Ok(Ingested {
                        row,
                        inserted: false,
                        lane: None,
                    });
                }
                if cfg.main_lane == MAIN_LANE {
                    ensure_main_lane(tx)?;
                }
                let ev = LaneEvent {
                    lane: LaneId(target.clone()),
                    kind: InputKind::User,
                    source: route.source.to_owned(),
                    source_msg_id: format!("msg:{row}"),
                    origin: Origin {
                        kind: OriginKind::Owner,
                        label: "飞书私聊".to_owned(),
                    },
                    device: None,
                    payload: InputPayload {
                        text,
                        data: json!({ "message_row": row }),
                        ..InputPayload::default()
                    },
                    not_before: None,
                };
                match post_in_tx(tx, &ev) {
                    Ok(p) if !p.duplicate => lane = Some(target),
                    Ok(_) => {}
                    Err(e) => return Err(IngestError::Lane(e)),
                }
            }
            return Ok(Ingested {
                row,
                inserted: false,
                lane,
            });
        }
        return Ok(Ingested {
            row,
            inserted: false,
            lane: None,
        });
    }

    let chat_type = match &msg.chat_type {
        Some(t) => Some(t.clone()),
        // History items carry no chat type. On a fresh database nothing is known yet, but the owner↔bot
        // DM, when configured, is p2p by definition: the owner's words there still reach the main lane.
        None => known_chat_type(tx, &msg.chat_id)?.or_else(|| {
            (cfg.owner_dm_chat.as_deref() == Some(msg.chat_id.as_str())).then(|| "p2p".to_owned())
        }),
    };
    let kind = sender_kind(tx, cfg, msg)?;
    let route = route(cfg, chat_type.as_deref(), &msg.chat_id, kind);
    let to_lane = route.lane.is_some();
    // Bot's own messages and owner DMs (handled by the agent) are not triage material.
    let triage = if kind == "bot" || to_lane {
        "skipped"
    } else {
        "pending"
    };
    let text = msg.text();
    // No ids here: `media_json` is not a `_ref` column.
    let media = json!({ "msg_type": msg.msg_type, "chat_type": chat_type });
    let sender_ref = msg
        .sender_id
        .clone()
        .unwrap_or_else(|| "unknown".to_owned());

    // Reply relations and mentions stay as refs: triage decides "answered" from them (migration 4).
    let mut mentions: Vec<&str> = msg
        .mentions
        .iter()
        .filter_map(|m| m.open_id.as_deref())
        .collect();
    // 「@所有人」 reaches the owner too: kept as a reserved value so triage can treat it like an @.
    if msg.mentions.iter().any(|m| m.key == MENTION_ALL) || msg.content.contains(MENTION_ALL) {
        mentions.push(MENTION_ALL);
    }
    let mention_refs = (!mentions.is_empty())
        .then(|| serde_json::to_string(&mentions))
        .transpose()
        .map_err(StoreError::from)?;
    tx.prepare_cached(
        "INSERT INTO messages(surface, chat_ref, thread_ref, msg_ref, sender_ref, sender_kind, ts, text, media_json,
                              triage_status, parent_ref, root_ref, mention_refs)
         VALUES ('feishu', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?
    .execute(params![
        msg.chat_id,
        msg.thread_id,
        msg.message_id,
        sender_ref,
        kind,
        msg.create_time_ms,
        text,
        media.to_string(),
        triage,
        msg.parent_id,
        msg.root_id,
        mention_refs,
    ])?;
    let row = tx.last_insert_rowid();

    let now = tx.now();
    for m in &msg.mentions {
        if let Some(id) = m.open_id.as_deref().filter(|_| !m.name.is_empty()) {
            upsert_name(tx, "person", id, &m.name, now)?;
        }
    }
    tx.prepare_cached(
        "INSERT INTO source_cursors(surface, chat_ref, last_ts, last_msg_ref, updated_at)
         VALUES ('feishu', ?1, ?2, ?3, ?4)
         ON CONFLICT(surface, chat_ref) DO UPDATE SET
           last_msg_ref = CASE WHEN excluded.last_ts >= last_ts THEN excluded.last_msg_ref ELSE last_msg_ref END,
           last_ts = max(last_ts, excluded.last_ts),
           updated_at = excluded.updated_at",
    )?
    .execute(params![msg.chat_id, msg.create_time_ms, msg.message_id, now])?;

    let mut lane = None;
    if let Some(target) = route.lane {
        // DESIGN §寸6: only the owner's own live DM turn may flip water level (`/rest` / `/normal`
        // or short Chinese phrase). Never triggered from groups, others, backfill, or agent runs.
        if maybe_handle_owner_dm_water_level(tx, cfg, msg, &text, is_backfill) {
            return Ok(Ingested {
                row,
                inserted: true,
                lane: None,
            });
        }
        // The main lane is created on demand so the message is never lost to a missing lane row.
        if cfg.main_lane == MAIN_LANE {
            ensure_main_lane(tx)?;
        }
        // The owner's own words: `kind = user` from the owner, whatever the channel (lane posting
        // conventions). Keyed on the message row, so ids stay in `_ref` columns and re-delivery cannot
        // add a second input.
        let ev = LaneEvent {
            lane: LaneId(target.clone()),
            kind: InputKind::User,
            source: route.source.to_owned(),
            source_msg_id: format!("msg:{row}"),
            origin: Origin {
                kind: OriginKind::Owner,
                label: "飞书私聊".to_owned(),
            },
            device: None,
            payload: InputPayload {
                text: text.clone(),
                data: json!({ "message_row": row }),
                ..InputPayload::default()
            },
            not_before: None,
        };
        match post_in_tx(tx, &ev) {
            Ok(p) if !p.duplicate => lane = Some(target),
            Ok(_) => {}
            // A configured lane that does not exist must not fail storing the message itself.
            Err(LaneError::UnknownLane(l)) => {
                warn!(lane = %l.0, "owner DM not routed: lane does not exist");
            }
            Err(e) => return Err(e.into()),
        }
    } else if !is_backfill && chat_type.as_deref() == Some("group") && kind != "bot" {
        // Issue #507: live non-bot group messages may wake an owner-confirmed `group_agent` on its
        // isolated `feishu:chat:<chat_id>` mirror lane (`OriginKind::Other` -> `SelfScope::None`).
        match crate::feishu::group_agent::maybe_route_group_message(tx, cfg, msg, row, kind, &text) {
            Ok(crate::feishu::group_agent::GroupRouteOutcome::Routed { lane: routed_lane }) => {
                lane = Some(routed_lane);
            }
            Ok(_) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Ingested {
        row,
        inserted: true,
        lane,
    })
}

pub(crate) fn upsert_name(
    tx: &WriteTx<'_>,
    kind: &str,
    id: &str,
    display: &str,
    now: i64,
) -> rusqlite::Result<()> {
    let display = display.trim();
    if display.is_empty() {
        return Ok(());
    }
    tx.prepare_cached(
        "INSERT INTO names(kind, ref, display, updated_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(kind, ref) DO UPDATE SET display = excluded.display, updated_at = excluded.updated_at
         WHERE display <> excluded.display",
    )?
    .execute(params![kind, id, display, now])?;
    Ok(())
}

/// The [`EventHandler`] wired into `FeishuWsClient`: messages → [`Ingest`], card clicks → sink.
/// Returns only after the write committed, so a Feishu ack always means "stored".
pub struct FeishuInbound {
    ingest: Arc<Ingest>,
    cards: Arc<dyn CardActionSink>,
}

impl FeishuInbound {
    pub fn new(ingest: Arc<Ingest>, cards: Arc<dyn CardActionSink>) -> Self {
        Self { ingest, cards }
    }
}

impl EventHandler for FeishuInbound {
    fn handle(
        &self,
        event: FeishuEvent,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Value>, FeishuError>> + Send + '_>> {
        Box::pin(async move {
            match event {
                FeishuEvent::ImMessageReceiveV1 { event, .. } => {
                    let msg = IncomingMessage::from_event(&event);
                    let out = self
                        .ingest
                        .ingest(msg)
                        .await
                        .map_err(|e| FeishuError::Handler(e.to_string()))?;
                    debug!(
                        row = out.row,
                        inserted = out.inserted,
                        routed = out.lane.is_some(),
                        "feishu message stored"
                    );
                    Ok(None)
                }
                FeishuEvent::CardActionTrigger { header, event, .. } => {
                    self.cards.on_card_action(header, *event).await
                }
                FeishuEvent::Unknown { header, .. } => {
                    debug!(event_type = %header.event_type, "feishu event ignored");
                    Ok(None)
                }
            }
        })
    }
}

/// What one backfill pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackfillReport {
    pub chats: usize,
    pub fetched: usize,
    pub inserted: usize,
    pub failed_chats: usize,
}

/// Re-reads chat history for a time window and feeds it through [`Ingest`].
pub struct Backfiller {
    ingest: Arc<Ingest>,
    history: Arc<dyn MessageHistory>,
    redactor: Redactor,
    pub slack: Duration,
    pub max_lookback: Duration,
    /// Delays between retries of chats that failed ([`STARTUP_RETRY`], [`OUTAGE_RETRY`]; tests shrink them).
    pub startup_retry: Vec<Duration>,
    pub outage_retry: Vec<Duration>,
    // Reconnects can come in quick succession; overlapping passes would only duplicate API calls.
    running: tokio::sync::Mutex<()>,
}

impl Backfiller {
    pub fn new(ingest: Arc<Ingest>, history: Arc<dyn MessageHistory>, redactor: Redactor) -> Self {
        Self {
            ingest,
            history,
            redactor,
            slack: DEFAULT_BACKFILL_SLACK,
            max_lookback: DEFAULT_MAX_LOOKBACK,
            startup_retry: STARTUP_RETRY.to_vec(),
            outage_retry: OUTAGE_RETRY.to_vec(),
            running: tokio::sync::Mutex::new(()),
        }
    }

    /// After a reconnect: every known chat, from just before the drop until now, or from its own cursor
    /// when that is older (an earlier catch-up that failed for it is redone, not lost), never further
    /// back than `max_lookback`. Failed chats are retried ([`Self::outage_retry`]).
    pub async fn backfill_outage(
        &self,
        disconnected_at_ms: i64,
        until_ms: i64,
    ) -> Result<BackfillReport, IngestError> {
        let slack = self.slack.as_millis() as i64;
        let floor = until_ms - self.max_lookback.as_millis() as i64;
        let from = disconnected_at_ms - slack;
        let windows = self
            .chats()
            .await?
            .into_iter()
            .map(|(c, last)| (c, last.map_or(from, |t| (t - slack).min(from)).max(floor)))
            .collect();
        self.run_with_retries(windows, until_ms, &self.outage_retry)
            .await
    }

    /// At hub start (after the long connection is up): each chat from its own cursor (capped at
    /// `max_lookback`) until now. Failed chats are retried with the same windows
    /// ([`Self::startup_retry`]): live messages move the cursors meanwhile, so recomputing would skip
    /// the gap.
    pub async fn backfill_since_cursors(
        &self,
        until_ms: i64,
    ) -> Result<BackfillReport, IngestError> {
        let floor = until_ms - self.max_lookback.as_millis() as i64;
        let slack = self.slack.as_millis() as i64;
        let windows = self
            .chats()
            .await?
            .into_iter()
            .map(|(c, last)| (c, last.map_or(floor, |t| (t - slack).max(floor))))
            .collect();
        self.run_with_retries(windows, until_ms, &self.startup_retry)
            .await
    }

    async fn run_with_retries(
        &self,
        windows: Vec<(String, i64)>,
        until_ms: i64,
        delays: &[Duration],
    ) -> Result<BackfillReport, IngestError> {
        let (mut report, mut failed) = self.run(windows, until_ms).await?;
        for delay in delays {
            if failed.is_empty() {
                break;
            }
            tokio::time::sleep(*delay).await;
            let (again, still) = self.run(failed, until_ms).await?;
            report.fetched += again.fetched;
            report.inserted += again.inserted;
            report.failed_chats = still.len();
            failed = still;
        }
        Ok(report)
    }

    /// Chats to scan → their cursor (if any): every chat we have a cursor for, plus the bot's groups.
    /// Group names are cached into `names` on the way (12 §6 acceptance 2).
    async fn chats(&self) -> Result<BTreeMap<String, Option<i64>>, IngestError> {
        let mut out: BTreeMap<String, Option<i64>> = self
            .ingest
            .store
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT chat_ref, last_ts FROM source_cursors WHERE surface = 'feishu'",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((r.get::<_, String>(0)?, Some(r.get::<_, i64>(1)?)))
                    })?
                    .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
                Ok::<_, IngestError>(rows)
            })
            .await?;

        let mut groups = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_PAGES_PER_CHAT {
            match self.history.list_chats(token.as_deref()).await {
                Ok(page) => {
                    groups.extend(page.items);
                    token = page.next;
                    if token.is_none() {
                        break;
                    }
                }
                // Cursors alone still cover every chat that has spoken since the db started.
                Err(e) => {
                    warn!(error = %self.redactor.redact(&e.to_string()), "feishu chat list failed; backfilling known chats only");
                    break;
                }
            }
        }
        // The owner↔bot DM is not in the group list; on a fresh database there is no cursor for it either.
        if let Some(dm) = self.ingest.snapshot_config().owner_dm_chat {
            out.entry(dm).or_insert(None);
        }
        if !groups.is_empty() {
            let named: Vec<(String, String)> = groups
                .iter()
                .filter(|g| !g.name.is_empty())
                .map(|g| (g.chat_id.clone(), g.name.clone()))
                .collect();
            self.ingest
                .store
                .write(move |tx| {
                    let now = tx.now();
                    for (id, name) in &named {
                        upsert_name(tx, "chat", id, name, now)?;
                    }
                    Ok::<_, IngestError>(())
                })
                .await?;
            for g in groups {
                out.entry(g.chat_id).or_insert(None);
            }
        }
        Ok(out)
    }

    /// One pass; returns the windows that failed (to retry as they were).
    async fn run(
        &self,
        windows: Vec<(String, i64)>,
        until_ms: i64,
    ) -> Result<(BackfillReport, Vec<(String, i64)>), IngestError> {
        let _guard = self.running.lock().await;
        let mut report = BackfillReport::default();
        let mut failed = Vec::new();
        // Feishu filters on whole seconds; round outward, with room for clock skew at the end.
        let end_s = until_ms.div_euclid(1000) + END_SLACK_S;
        for (chat, from_ms) in windows {
            report.chats += 1;
            let start_s = from_ms.max(0).div_euclid(1000);
            match self.backfill_chat(&chat, start_s, end_s, &mut report).await {
                Ok(()) => {}
                Err(e) => {
                    report.failed_chats += 1;
                    warn!(error = %self.redactor.redact(&e.to_string()), "feishu backfill failed for one chat");
                    failed.push((chat, from_ms));
                }
            }
        }
        info!(
            chats = report.chats,
            fetched = report.fetched,
            inserted = report.inserted,
            failed = report.failed_chats,
            "feishu backfill done"
        );
        Ok((report, failed))
    }

    async fn backfill_chat(
        &self,
        chat: &str,
        start_s: i64,
        end_s: i64,
        report: &mut BackfillReport,
    ) -> Result<(), IngestError> {
        let mut token: Option<String> = None;
        let mut chat_type: Option<Option<String>> = None;
        for _ in 0..MAX_PAGES_PER_CHAT {
            let page = self
                .history
                .list_messages(chat, start_s, end_s, token.as_deref())
                .await?;
            for item in page.items.iter().filter(|m| !m.deleted) {
                report.fetched += 1;
                if chat_type.is_none() {
                    let id = chat.to_owned();
                    chat_type = Some(
                        self.ingest
                            .store
                            .read(move |c| Ok::<_, IngestError>(known_chat_type(c, &id)?))
                            .await?,
                    );
                }
                let mut msg = IncomingMessage::from_history(item, chat_type.clone().flatten());
                if msg.chat_id.is_empty() {
                    chat.clone_into(&mut msg.chat_id);
                }
                if self.ingest.ingest_backfill(msg).await?.inserted {
                    report.inserted += 1;
                }
            }
            token = page.next;
            if token.is_none() {
                return Ok(());
            }
        }
        warn!("feishu backfill hit the page cap for one chat");
        Ok(())
    }
}

fn system_ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl ReconnectBackfillHook for Backfiller {
    fn on_reconnected(
        &self,
        ctx: ReconnectContext,
    ) -> Pin<Box<dyn Future<Output = Result<(), FeishuError>> + Send + '_>> {
        Box::pin(async move {
            let until = now_ms().max(system_ms(ctx.reconnected_at));
            self.backfill_outage(system_ms(ctx.disconnected_at), until)
                .await
                .map(|_| ())
                .map_err(|e| FeishuError::Handler(self.redactor.redact(&e.to_string())))
        })
    }
}

#[cfg(test)]
#[path = "ingest_tests.rs"]
pub(crate) mod tests;
