//! CardKit streaming cards (12 §6, P3): a card entity in streaming mode whose markdown element is replaced
//! with the full text as it grows, then streaming is closed.
//!
//! Updates are throttled: callers push the latest full text as often as they like; a writer task sends at
//! most one update per `min_interval`, always the newest text (intermediate texts are dropped, never
//! queued). P3 measured 40 updates at 300 ms and 100 ms gaps with 0 rate-limit errors, so the default is
//! 100 ms ※. On any failed update (rate limit or otherwise) the interval doubles (up to `max_interval`)
//! and the same text is retried; each success halves it back towards `min_interval`. Every request
//! carries a strictly increasing `sequence`, as CardKit requires.
//!
//! The final text matters most: it is retried until `final_deadline`, and if it still did not land the
//! whole card is replaced with it (which also ends streaming). [`StreamStats::final_delivered`] says
//! whether the reader ended up seeing it. Dropping a writer without `finish` still closes streaming.
//!
//! A card sent for a run is a side effect of that run: the caller counts it
//! ([`crate::lane::note_side_effect`], refusing when it returns `false`) before [`StreamWriter::open`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::feishu::openapi::{ApiCallError, BoxFut, OpenApi};

/// Longest one CardKit call may take ※. A request that hangs must not hold the final text past its
/// deadline (the whole-card fallback has to get its turn) or keep the writer from closing the card.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// `fut` bounded by `limit`; running out counts as an uncertain failure (it may still land, which is
/// harmless: the next update or the fallback carries the same text).
async fn timed<T>(
    limit: Duration,
    fut: BoxFut<'_, Result<T, ApiCallError>>,
) -> Result<T, ApiCallError> {
    tokio::time::timeout(limit, fut)
        .await
        .unwrap_or_else(|_| Err(ApiCallError::Uncertain("cardkit call timed out".into())))
}

/// Throttle settings. All are defaults ※; the hub config can override them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamConfig {
    /// At most one content update per this interval.
    pub min_interval: Duration,
    /// Ceiling for the interval after rate-limit backoff.
    pub max_interval: Duration,
    /// Give up on one update after this many rate-limited / failed tries (the next text still goes out).
    pub max_retries: u32,
    /// How long the final text keeps being retried before falling back to replacing the whole card.
    pub final_deadline: Duration,
}

/// `feishu.cardkit` in the hub config (milliseconds); missing fields keep the defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamConfigFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_interval_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_interval_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_deadline_ms: Option<u64>,
}

impl From<StreamConfigFile> for StreamConfig {
    fn from(f: StreamConfigFile) -> Self {
        let d = Self::default();
        let min_interval = f
            .min_interval_ms
            .map_or(d.min_interval, Duration::from_millis);
        Self {
            min_interval,
            max_interval: f
                .max_interval_ms
                .map_or(d.max_interval, Duration::from_millis)
                .max(min_interval),
            max_retries: f.max_retries.unwrap_or(d.max_retries),
            final_deadline: f
                .final_deadline_ms
                .map_or(d.final_deadline, Duration::from_millis),
        }
    }
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            min_interval: Duration::from_millis(100),
            max_interval: Duration::from_secs(2),
            max_retries: 3,
            final_deadline: Duration::from_secs(10),
        }
    }
}

/// Where the card message goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardTarget {
    /// Reply to a message (the usual case: answering in the chat it came from).
    Reply {
        message_id: String,
    },
    /// New message to a chat (`chat_id`) or a person (`open_id`).
    Chat {
        chat_id: String,
    },
    User {
        open_id: String,
    },
}

/// The CardKit calls the streamer needs. [`OpenApi`] implements it; tests use a recorder.
pub trait CardKitApi: Send + Sync {
    /// Creates a card entity from card JSON 2.0; returns `card_id`.
    fn create_card<'a>(&'a self, card: &'a Value) -> BoxFut<'a, Result<String, ApiCallError>>;
    /// Sends a message that shows the card entity; returns the message id.
    fn send_card<'a>(
        &'a self,
        target: &'a CardTarget,
        card_id: &'a str,
    ) -> BoxFut<'a, Result<String, ApiCallError>>;
    /// Replaces an element's content with `content` (full text, not a delta).
    fn update_text<'a>(
        &'a self,
        card_id: &'a str,
        element_id: &'a str,
        content: &'a str,
        sequence: u64,
    ) -> BoxFut<'a, Result<(), ApiCallError>>;
    /// Turns streaming mode off (the card stops showing the typing state).
    fn close_streaming<'a>(
        &'a self,
        card_id: &'a str,
        sequence: u64,
    ) -> BoxFut<'a, Result<(), ApiCallError>>;
    /// Replaces the whole card entity (fallback when the final text update would not land).
    fn replace_card<'a>(
        &'a self,
        card_id: &'a str,
        card: &'a Value,
        sequence: u64,
    ) -> BoxFut<'a, Result<(), ApiCallError>>;
}

#[derive(Deserialize)]
struct CardIdData {
    #[serde(default)]
    card_id: String,
}

#[derive(Deserialize)]
struct MessageIdData {
    #[serde(default)]
    message_id: String,
}

impl CardKitApi for OpenApi {
    fn create_card<'a>(&'a self, card: &'a Value) -> BoxFut<'a, Result<String, ApiCallError>> {
        Box::pin(async move {
            let d: CardIdData = self
                .call(
                    reqwest::Method::POST,
                    "/cardkit/v1/cards",
                    &[],
                    Some(&json!({ "type": "card_json", "data": card.to_string() })),
                )
                .await?;
            Ok(d.card_id)
        })
    }

    fn send_card<'a>(
        &'a self,
        target: &'a CardTarget,
        card_id: &'a str,
    ) -> BoxFut<'a, Result<String, ApiCallError>> {
        Box::pin(async move {
            let content = json!({ "type": "card", "data": { "card_id": card_id } }).to_string();
            let d: MessageIdData = match target {
                CardTarget::Reply { message_id } => {
                    self.call(
                        reqwest::Method::POST,
                        &format!("/im/v1/messages/{message_id}/reply"),
                        &[],
                        Some(&json!({ "msg_type": "interactive", "content": content })),
                    )
                    .await?
                }
                CardTarget::Chat { chat_id } => {
                    self.call(
                        reqwest::Method::POST,
                        "/im/v1/messages",
                        &[("receive_id_type", "chat_id".to_owned())],
                        Some(
                            &json!({ "receive_id": chat_id, "msg_type": "interactive", "content": content }),
                        ),
                    )
                    .await?
                }
                CardTarget::User { open_id } => {
                    self.call(
                        reqwest::Method::POST,
                        "/im/v1/messages",
                        &[("receive_id_type", "open_id".to_owned())],
                        Some(
                            &json!({ "receive_id": open_id, "msg_type": "interactive", "content": content }),
                        ),
                    )
                    .await?
                }
            };
            Ok(d.message_id)
        })
    }

    fn update_text<'a>(
        &'a self,
        card_id: &'a str,
        element_id: &'a str,
        content: &'a str,
        sequence: u64,
    ) -> BoxFut<'a, Result<(), ApiCallError>> {
        Box::pin(async move {
            let _: Value = self
                .call(
                    reqwest::Method::PUT,
                    &format!("/cardkit/v1/cards/{card_id}/elements/{element_id}/content"),
                    &[],
                    Some(&json!({ "content": content, "sequence": sequence })),
                )
                .await?;
            Ok(())
        })
    }

    fn close_streaming<'a>(
        &'a self,
        card_id: &'a str,
        sequence: u64,
    ) -> BoxFut<'a, Result<(), ApiCallError>> {
        Box::pin(async move {
            let settings = json!({ "config": { "streaming_mode": false } }).to_string();
            let _: Value = self
                .call(
                    reqwest::Method::PATCH,
                    &format!("/cardkit/v1/cards/{card_id}/settings"),
                    &[],
                    Some(&json!({ "settings": settings, "sequence": sequence })),
                )
                .await?;
            Ok(())
        })
    }

    fn replace_card<'a>(
        &'a self,
        card_id: &'a str,
        card: &'a Value,
        sequence: u64,
    ) -> BoxFut<'a, Result<(), ApiCallError>> {
        Box::pin(async move {
            let _: Value = self
                .call(
                    reqwest::Method::PUT,
                    &format!("/cardkit/v1/cards/{card_id}"),
                    &[],
                    Some(&json!({
                        "card": { "type": "card_json", "data": card.to_string() },
                        "sequence": sequence,
                    })),
                )
                .await?;
            Ok(())
        })
    }
}

/// Rate limited: Feishu's frequency-limit code, HTTP 429 (JSON or not, see `OpenApi::call`), and the
/// CardKit "too frequent" family. Counted separately; every failure backs off the same way.
pub fn is_rate_limited(e: &ApiCallError) -> bool {
    matches!(e, ApiCallError::Code { http: 429, .. })
        || matches!(e, ApiCallError::Code { code, .. } if [99_991_400, 230_020, 300_317].contains(code))
}

/// The element the streamer writes into.
pub const STREAM_ELEMENT: &str = "stream_md";

/// Card JSON 2.0 in streaming mode with one markdown element.
pub fn streaming_card(title: Option<&str>, initial: &str) -> Value {
    card_json(title, initial, true)
}

fn card_json(title: Option<&str>, initial: &str, streaming: bool) -> Value {
    let mut card = json!({
        "schema": "2.0",
        "config": { "streaming_mode": streaming, "update_multi": true },
        "body": { "elements": [
            { "tag": "markdown", "content": if initial.is_empty() { "…" } else { initial }, "element_id": STREAM_ELEMENT }
        ]},
    });
    if let Some(t) = title {
        card["header"] = json!({ "title": { "tag": "plain_text", "content": t } });
        card["config"]["summary"] = json!({ "content": t });
    }
    card
}

/// What the writer did (logs, tests, and the numbers for log.md).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamStats {
    /// Content updates that Feishu accepted.
    pub updates: u64,
    /// Texts pushed by the caller that were superseded before going out.
    pub coalesced: u64,
    pub rate_limited: u64,
    /// Updates given up after `max_retries` (a later text still went out).
    pub dropped: u64,
    /// Failed updates other than rate limits (they back off too).
    pub errors: u64,
    pub closed: bool,
    /// The reader sees the final text: its update landed, or the whole-card fallback did.
    pub final_delivered: bool,
    /// The final text needed the whole-card replacement.
    pub final_by_replace: bool,
}

/// Handle to a streaming card. Push the full text as it grows; `finish` sends the final text and closes
/// streaming. Dropping without `finish` stops the writer after its in-flight update and closes streaming
/// (the card keeps the last text that landed).
pub struct StreamWriter {
    text: watch::Sender<Option<String>>,
    finish: Option<oneshot::Sender<String>>,
    done: Option<oneshot::Receiver<StreamStats>>,
    pushed: Arc<AtomicU64>,
    pub card_id: String,
    pub message_id: String,
}

impl StreamWriter {
    /// Creates the card entity, sends it to `target`, and starts the writer.
    pub async fn open(
        api: Arc<dyn CardKitApi>,
        target: &CardTarget,
        title: Option<&str>,
        initial: &str,
        cfg: StreamConfig,
    ) -> Result<Self, ApiCallError> {
        let card_id = api.create_card(&streaming_card(title, initial)).await?;
        let message_id = api.send_card(target, &card_id).await?;
        Ok(Self::start_titled(
            api,
            card_id,
            message_id,
            title.map(str::to_owned),
            cfg,
        ))
    }

    /// Starts the writer for an existing streaming card.
    pub fn start(
        api: Arc<dyn CardKitApi>,
        card_id: String,
        message_id: String,
        cfg: StreamConfig,
    ) -> Self {
        Self::start_titled(api, card_id, message_id, None, cfg)
    }

    /// [`Self::start`] with the card's title, kept for the whole-card fallback of the final text.
    pub fn start_titled(
        api: Arc<dyn CardKitApi>,
        card_id: String,
        message_id: String,
        title: Option<String>,
        cfg: StreamConfig,
    ) -> Self {
        let (text_tx, text_rx) = watch::channel(None);
        let (fin_tx, fin_rx) = oneshot::channel();
        let (done_tx, done_rx) = oneshot::channel();
        let pushed = Arc::new(AtomicU64::new(0));
        tokio::spawn(writer(
            api,
            WriterCard {
                id: card_id.clone(),
                title,
            },
            cfg,
            text_rx,
            fin_rx,
            done_tx,
            pushed.clone(),
        ));
        Self {
            text: text_tx,
            finish: Some(fin_tx),
            done: Some(done_rx),
            pushed,
            card_id,
            message_id,
        }
    }

    /// Latest full text. Cheap; never blocks on the network.
    pub fn push(&self, full_text: impl Into<String>) {
        self.pushed.fetch_add(1, Ordering::Relaxed);
        self.text.send_replace(Some(full_text.into()));
    }

    /// Sends `final_text` (respecting the interval), closes streaming, and returns the stats.
    pub async fn finish(mut self, final_text: impl Into<String>) -> StreamStats {
        if let Some(f) = self.finish.take() {
            let _ = f.send(final_text.into());
        }
        match self.done.take() {
            Some(rx) => rx.await.unwrap_or_default(),
            None => StreamStats::default(),
        }
    }
}

struct Cursor {
    seq: u64,
    interval: Duration,
    last_at: Option<Instant>,
    sent: Option<String>,
    stats: StreamStats,
    /// The card was deleted: stop calling for it.
    gone: bool,
}

impl Cursor {
    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }
}

/// One content update with the interval honoured and backoff on every failure. Normal updates give up
/// after `max_retries`; with `until` (the final text) it keeps trying until that time. `true` = landed.
async fn send_one(
    api: &dyn CardKitApi,
    card_id: &str,
    cfg: &StreamConfig,
    cur: &mut Cursor,
    text: &str,
    until: Option<Instant>,
) -> bool {
    if cur.sent.as_deref() == Some(text) {
        return true;
    }
    if cur.gone {
        return false;
    }
    let mut attempt: u32 = 0;
    loop {
        if let Some(at) = cur.last_at {
            let next = at + cur.interval;
            if until.is_some_and(|u| next > u) {
                break;
            }
            tokio::time::sleep_until(next).await;
        }
        // The final text's calls also stop at its deadline, so the fallback still runs on time.
        let limit = match until {
            Some(u) => {
                let left = u.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                left.min(CALL_TIMEOUT)
            }
            None => CALL_TIMEOUT,
        };
        let seq = cur.next_seq();
        cur.last_at = Some(Instant::now());
        match timed(limit, api.update_text(card_id, STREAM_ELEMENT, text, seq)).await {
            Ok(()) => {
                cur.stats.updates += 1;
                cur.sent = Some(text.to_owned());
                // Back towards the configured pace, a step per success.
                cur.interval = (cur.interval / 2).max(cfg.min_interval);
                return true;
            }
            Err(e) if e.is_gone() => {
                warn!("cardkit card is gone (deleted?); stopping this stream");
                cur.gone = true;
                cur.stats.dropped += 1;
                return false;
            }
            Err(e) => {
                if is_rate_limited(&e) {
                    cur.stats.rate_limited += 1;
                } else {
                    cur.stats.errors += 1;
                    warn!(error = %e, attempt, "cardkit update failed");
                }
                cur.interval = (cur.interval * 2).min(cfg.max_interval);
                debug!(
                    interval_ms = cur.interval.as_millis() as u64,
                    "cardkit update backing off"
                );
            }
        }
        attempt += 1;
        if until.is_none() && attempt > cfg.max_retries {
            break;
        }
    }
    cur.stats.dropped += 1;
    false
}

/// The card a writer owns: its id, and its title for the whole-card fallback.
struct WriterCard {
    id: String,
    title: Option<String>,
}

async fn writer(
    api: Arc<dyn CardKitApi>,
    card: WriterCard,
    cfg: StreamConfig,
    mut text: watch::Receiver<Option<String>>,
    mut finish: oneshot::Receiver<String>,
    done: oneshot::Sender<StreamStats>,
    pushed: Arc<AtomicU64>,
) {
    let mut cur = Cursor {
        seq: 0,
        interval: cfg.min_interval,
        last_at: None,
        sent: None,
        stats: StreamStats::default(),
        gone: false,
    };
    let final_text = loop {
        if cur.gone {
            break None;
        }
        tokio::select! {
            biased;
            f = &mut finish => break f.ok(),
            changed = text.changed() => {
                if changed.is_err() {
                    break None;
                }
                // Wait for our turn first, then take the newest text: whatever arrived meanwhile wins.
                if let Some(at) = cur.last_at {
                    tokio::time::sleep_until(at + cur.interval).await;
                }
                let latest = text.borrow_and_update().clone();
                if let Some(t) = latest {
                    send_one(api.as_ref(), &card.id, &cfg, &mut cur, &t, None).await;
                }
            }
        }
    };
    let mut closed_by_replace = false;
    if let Some(t) = final_text.filter(|_| !cur.gone) {
        let until = Instant::now() + cfg.final_deadline;
        if send_one(api.as_ref(), &card.id, &cfg, &mut cur, &t, Some(until)).await {
            cur.stats.final_delivered = true;
        } else if !cur.gone {
            // The element update would not land: replace the whole card (non-streaming) with the final
            // text, so the reader is not left with a half answer.
            let seq = cur.next_seq();
            let full = card_json(card.title.as_deref(), &t, false);
            match timed(CALL_TIMEOUT, api.replace_card(&card.id, &full, seq)).await {
                Ok(()) => {
                    cur.stats.final_delivered = true;
                    cur.stats.final_by_replace = true;
                    closed_by_replace = true;
                }
                Err(e) => warn!(error = %e, "cardkit final text not delivered"),
            }
        }
    }
    // Closed on finish and on drop alike: a dropped writer must not leave the card "typing" forever.
    if closed_by_replace {
        cur.stats.closed = true;
    } else if !cur.gone {
        let seq = cur.next_seq();
        match timed(CALL_TIMEOUT, api.close_streaming(&card.id, seq)).await {
            Ok(()) => cur.stats.closed = true,
            Err(e) => warn!(error = %e, "cardkit close streaming failed"),
        }
    }
    // Approximate: pushes that never went out on their own (the final text is not a push).
    let total = pushed.load(Ordering::Relaxed);
    cur.stats.coalesced = total.saturating_sub(cur.stats.updates);
    let _ = done.send(cur.stats);
}

#[cfg(test)]
#[path = "cardkit_tests.rs"]
mod tests;
